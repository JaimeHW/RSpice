//! Linking a stimulus, drawn through a whole application.

use crate::workbench::app::RSpiceApp;
use crate::workbench::app_state::AppState;
use rspice_app_design::properties::source_preview::MiniCache;
use rspice_app_design::properties::source_preview::ensure_minis;
use rspice_app_design::workbench::app::dialogs::stimulus_link::use_stimulus::{
    stepped, use_groups,
};
use rspice_app_design::workbench::app::dialogs::stimulus_link::*;
use rspice_app_state::simulation::stimulus_realize::PreviewTiming;
use rspice_app_state::state::Component;
use rspice_app_state::state::stimulus_library::definition::StimulusDefinition;
use rspice_app_state::state::{ComponentType, Point};
#[cfg(not(target_arch = "wasm32"))]
use rspice_app_workbench::ui::tokens::Mode;
#[cfg(not(target_arch = "wasm32"))]
use rspice_ui_kit::raster::HeadlessContext as _;

/// Save the instance's waveform as the dialog's primary does, over the whole
/// state.
fn commit_save(state: &mut AppState, component_id: u64) -> Result<String, String> {
    rspice_app_design::workbench::app::dialogs::stimulus_link::commit_save(
        &state.design.stimulus_link,
        &mut state.design.selected_stimulus_definition,
        &mut state.model,
        component_id,
    )
}

/// The library's stimulus called `name`.
fn held(app: &RSpiceApp, name: &str) -> StimulusDefinition {
    app.state
        .model
        .workspace
        .content
        .stimulus_library
        .by_name(name)
        .cloned()
        .expect("held")
}

/// A library holding nothing this instance could ever use.
fn kind_only_fixture() -> (RSpiceApp, u64) {
    let mut app = RSpiceApp::test_instance();
    let id = app
        .state
        .model
        .schematic
        .add_component(ComponentType::VoltageSourcePulse, Point::new(40, 40));
    for held in [
        definition("leak", ComponentType::CurrentSource, "1u", ""),
        definition(
            "probe_tone",
            ComponentType::CurrentSourceSin,
            "0",
            "ia=1u freq=10k",
        ),
    ] {
        app.state
            .model
            .workspace
            .content
            .stimulus_library
            .insert(held)
            .expect("insert");
    }
    (app, id)
}

/// The groups the list would show, with every mini already evaluated.
fn groups_of(app: &RSpiceApp, id: u64, filter: &str, cache: &mut MiniCache) -> Vec<String> {
    ensure_minis(
        cache,
        &app.state.model.workspace.content.stimulus_library,
        None,
        PreviewTiming::default(),
        &rspice_app_state::simulation::stimulus_realize::PreviewVariables::none(),
    );
    let component = instance_of(app, id);
    use_groups(
        app.state.workbench.messages(),
        &app.state.model,
        &component,
        filter,
        cache,
    )
    .into_iter()
    .flat_map(|group| {
        std::iter::once(group.label).chain(group.rows.into_iter().map(|row| row.name))
    })
    .collect()
}

fn nets_of(app: &RSpiceApp, id: u64) -> Vec<String> {
    rspice_app_state::simulation::placed_sources::placed_sources(
        &app.state.model.schematic,
        &app.state.model.workspace.content.stimulus_library,
        None,
        None,
    )
    .into_iter()
    .find(|source| source.component_id == id)
    .map(|source| source.nets)
    .unwrap_or_default()
}

/// Using a stimulus of another type on the same quantity changes the
/// instance's type, makes it follow the stimulus, and leaves both terminals on
/// the nets they were on. Undo restores the type and the old drive together,
/// because the whole thing is one component transaction.
#[test]
fn using_a_stimulus_of_another_type_changes_the_type_and_keeps_both_nets() {
    let (mut app, id) = fixture();
    let before = nets_of(&app, id);
    assert_eq!(before.len(), 2, "the fixture source has two terminals");
    let old = instance_of(&app, id);

    let held = held(&app, "sensor_drive");
    let line = commit_use(&mut app.state.model, &[id], &held).expect("the use commits");
    assert!(line.contains("follows sensor_drive"), "{line}");

    let component = instance_of(&app, id);
    assert_eq!(component.kind, ComponentType::VoltageSourceSin);
    assert_eq!(component.follows, Some(held.id()));
    let driven = app
        .state
        .model
        .workspace
        .content
        .stimulus_library
        .driven(&component)
        .into_owned();
    assert_eq!(driven.value, "0");
    assert_eq!(driven.params, "va=3m freq=1k");
    assert_eq!(nets_of(&app, id), before, "both terminals keep their nets");

    assert!(app.state.model.schematic.undo(), "the use is undoable");
    let restored = instance_of(&app, id);
    assert_eq!(restored.kind, ComponentType::VoltageSourcePulse);
    assert_eq!(restored.follows, None);
    assert_eq!(
        (restored.value, restored.params),
        (old.value, old.params),
        "one undo takes back the type and the drive together"
    );
}

/// Same type, same quantity: the source follows the stimulus and keeps its
/// own fields, while the stimulus's drive replaces its own.
#[test]
fn using_a_stimulus_of_the_same_type_keeps_the_sources_own_fields() {
    let (mut app, id) = fixture();
    let mut own = instance_of(&app, id);
    own.params = "v2=5 rs=2 cpar=1p".to_owned();
    app.state
        .model
        .edit_component_transaction(&instance_of(&app, id), own, "fixture fields")
        .expect("the fixture edit commits");
    let held = definition(
        "clock",
        ComponentType::VoltageSourcePulse,
        "0",
        "v2=1.8 pw=1u per=2u",
    );
    app.state
        .model
        .workspace
        .content
        .stimulus_library
        .insert(held.clone())
        .expect("insert");

    let line = commit_use(&mut app.state.model, &[id], &held).expect("the use commits");
    assert!(line.contains("follows clock"), "{line}");
    let component = instance_of(&app, id);
    assert_eq!(component.kind, ComponentType::VoltageSourcePulse);
    assert_eq!(component.follows, Some(held.id()));
    assert_eq!(
        component.params, "rs=2 cpar=1p",
        "only its own fields stay on it"
    );
    let driven = app
        .state
        .model
        .workspace
        .content
        .stimulus_library
        .driven(&component)
        .into_owned();
    assert_eq!(
        rspice_app_state::state::parse_params_string(&driven.params),
        rspice_app_state::state::parse_params_string("v2=1.8 pw=1u per=2u rs=2 cpar=1p"),
    );
}

/// Making two followers local copies is one undo step, and each writes the
/// netlist line it wrote while it followed: the stimulus's values become its
/// own, unchanged.
#[test]
fn a_local_copy_of_several_followers_writes_the_same_lines_in_one_step() {
    let (mut app, first) = fixture();
    let second = app
        .state
        .model
        .schematic
        .add_component(ComponentType::VoltageSourcePulse, Point::new(200, 40));
    let held = held(&app, "sensor_drive");
    commit_use(&mut app.state.model, &[first, second], &held).expect("both follow");
    let line_of = |app: &RSpiceApp, id: u64| {
        rspice_app_state::simulation::stimulus_realize::stated_card_text(
            &instance_of(app, id),
            ["drive", "0"],
            &app.state.model.workspace.content.stimulus_library,
        )
    };
    let before = [line_of(&app, first), line_of(&app, second)];
    for line in &before {
        assert!(
            line.as_ref().is_ok_and(|line| line.contains("SIN")),
            "{line:?}"
        );
    }

    let said = app
        .state
        .model
        .make_local_copies(&[first, second])
        .expect("both become local");
    assert_eq!(said, "V1 and V2 hold their own values now.");
    for id in [first, second] {
        assert_eq!(instance_of(&app, id).follows, None);
    }
    assert_eq!(
        [line_of(&app, first), line_of(&app, second)],
        before,
        "each writes the line it wrote while it followed"
    );

    assert!(app.state.model.schematic.undo(), "the copy is undoable");
    for id in [first, second] {
        assert_eq!(
            instance_of(&app, id).follows,
            Some(held.id()),
            "one undo takes both back to following"
        );
    }
}

/// A follower whose stimulus was deleted is made local with its own type's
/// default drive, in one undo step, and saying it as a stimulus is refused:
/// it holds no waveform, so the stimulus saved would be empty.
#[test]
fn a_follower_of_a_deleted_stimulus_is_made_local_and_never_saved() {
    let (mut app, id) = fixture();
    let held = held(&app, "sensor_drive");
    commit_use(&mut app.state.model, &[id], &held).expect("follows");
    app.state
        .model
        .workspace
        .content
        .stimulus_library
        .delete(held.id())
        .expect("deleted");
    let orphan = instance_of(&app, id);

    let mut link = StimulusLinkDialogState::default();
    let refusal = open_stimulus_link(&mut link, &app.state.model, id, StimulusLinkMode::Save)
        .expect_err("nothing to save");
    assert!(
        refusal.contains("follows a deleted stimulus, so it has no waveform to save"),
        "{refusal}"
    );

    let said = app.state.model.make_local_copy(id).expect("made local");
    assert_eq!(
        said,
        "V1 now has its own Sinusoidal values; its stimulus was deleted."
    );
    let local = instance_of(&app, id);
    assert_eq!(local.follows, None);
    assert_eq!(local.kind, orphan.kind, "it keeps its type");
    assert_eq!(
        local.value,
        local.kind.default_value(),
        "it drives as a newly placed source of its type"
    );
    let line = rspice_app_state::simulation::stimulus_realize::stated_card_text(
        &local,
        ["drive", "0"],
        &app.state.model.workspace.content.stimulus_library,
    )
    .expect("a local source writes its line");
    assert!(line.contains("SIN"), "its type's default drive: {line}");

    assert!(
        app.state.model.schematic.undo(),
        "making it local is undoable"
    );
    assert_eq!(instance_of(&app, id), orphan, "one undo takes it back");
}

/// Using a stimulus of the other quantity is refused with the model's own
/// sentence, and the sheet is left exactly as it was.
#[test]
fn a_stimulus_of_the_other_quantity_is_refused_rather_than_converted() {
    let (mut app, id) = fixture();
    let before = instance_of(&app, id);
    let held = held(&app, "leak");
    let refusal =
        commit_use(&mut app.state.model, &[id], &held).expect_err("quantities do not convert");
    assert!(refusal.contains("own quantity"), "{refusal}");
    assert_eq!(instance_of(&app, id), before);
}

/// The list is grouped by what using a stimulus would do to this instance:
/// the same type first, then the ones that change its type. A stimulus of the
/// other quantity can never drive it, so it is not listed at all.
#[test]
fn the_list_groups_stimuli_by_what_using_them_would_do() {
    let (app, id) = wide_fixture();
    let mut cache = MiniCache::new();
    assert_eq!(
        groups_of(&app, id, "", &mut cache),
        [
            "Same type \u{00b7} Pulse \u{00b7} keeps own fields",
            "clock",
            "Other types \u{00b7} changes type",
            "bias_rail",
            "sensor_drive",
        ],
        "type order inside a group, then name"
    );
}

/// A library holding only the other quantity's stimuli has nothing this
/// source could follow, so Use refuses to open and says what to make first.
#[test]
fn a_library_of_the_other_quantity_refuses_to_open_use() {
    let (mut app, id) = kind_only_fixture();
    let refusal = open_stimulus_link(
        &mut app.state.design.stimulus_link,
        &app.state.model,
        id,
        StimulusLinkMode::Use,
    )
    .expect_err("nothing here can drive a voltage source");
    assert!(
        refusal.contains("no voltage stimulus yet. Save a voltage source as one first"),
        "{refusal}"
    );
    assert!(!app.state.design.stimulus_link.open);
}

/// The filter narrows the rows and keeps the labels of the groups that still
/// have one, so a reader can always see which of the two a match belongs to.
#[test]
fn the_filter_narrows_the_rows_and_keeps_the_group_labels() {
    let (app, id) = wide_fixture();
    let mut cache = MiniCache::new();
    assert_eq!(
        groups_of(&app, id, "sin", &mut cache),
        ["Other types \u{00b7} changes type", "sensor_drive"],
        "the type keyword matches, and the surviving group keeps its label"
    );
    assert_eq!(
        groups_of(&app, id, "CLO", &mut cache),
        [
            "Same type \u{00b7} Pulse \u{00b7} keeps own fields",
            "clock"
        ],
        "matching is case-insensitive and drops the groups that empty"
    );
    assert!(
        groups_of(&app, id, "nothing matches this", &mut cache).is_empty(),
        "a filter that matches nothing leaves no labels behind"
    );
}

/// A walk of the list crosses from one group into the next and stops at the
/// last row.
#[test]
fn arrow_keys_walk_across_the_groups_and_stop_at_the_ends() {
    let (app, id) = wide_fixture();
    let mut cache = MiniCache::new();
    ensure_minis(
        &mut cache,
        &app.state.model.workspace.content.stimulus_library,
        None,
        PreviewTiming::default(),
        &rspice_app_state::simulation::stimulus_realize::PreviewVariables::none(),
    );
    let component = instance_of(&app, id);
    let groups = use_groups(
        app.state.workbench.messages(),
        &app.state.model,
        &component,
        "",
        &cache,
    );

    let mut pick = stepped(&groups, None, 1).expect("the first reachable row");
    let mut walk = vec![pick.clone()];
    for _ in 0..6 {
        pick = stepped(&groups, Some(&pick), 1).expect("a next row");
        walk.push(pick.clone());
    }
    assert_eq!(
        walk,
        [
            "clock",
            "bias_rail",
            "sensor_drive",
            "sensor_drive",
            "sensor_drive",
            "sensor_drive",
            "sensor_drive"
        ],
        "the walk crosses the group boundary and stops at the last row"
    );
    assert_eq!(
        stepped(&groups, Some("sensor_drive"), -1).as_deref(),
        Some("bias_rail"),
        "and walks back the same way"
    );

    let (app, id) = kind_only_fixture();
    let component = instance_of(&app, id);
    let groups = use_groups(
        app.state.workbench.messages(),
        &app.state.model,
        &component,
        "",
        &cache,
    );
    assert!(
        stepped(&groups, None, 1).is_none(),
        "a library of nothing usable has nowhere to step to"
    );
}

/// Every stimulus's mini is evaluated once for as long as the dialog holds
/// it, and a stimulus whose fields change is evaluated again.
#[test]
fn the_list_minis_are_evaluated_once_per_stimulus_content() {
    let (mut app, _) = wide_fixture();
    let mut cache = MiniCache::new();
    let timing = PreviewTiming::default();
    let library = |app: &RSpiceApp| app.state.model.workspace.content.stimulus_library.clone();
    assert_eq!(
        ensure_minis(
            &mut cache,
            &library(&app),
            None,
            timing,
            &rspice_app_state::simulation::stimulus_realize::PreviewVariables::none()
        ),
        5,
        "the first frame evaluates every stimulus the library holds"
    );
    for _ in 0..3 {
        assert_eq!(
            ensure_minis(
                &mut cache,
                &library(&app),
                None,
                timing,
                &rspice_app_state::simulation::stimulus_realize::PreviewVariables::none()
            ),
            0,
            "later frames evaluate nothing"
        );
    }

    app.state
        .model
        .workspace
        .content
        .stimulus_library
        .insert(definition(
            "ramp",
            ComponentType::VoltageSourcePwl,
            "0 0 1u 5",
            "",
        ))
        .expect("insert");
    assert_eq!(
        ensure_minis(
            &mut cache,
            &library(&app),
            None,
            timing,
            &rspice_app_state::simulation::stimulus_realize::PreviewVariables::none()
        ),
        1,
        "a stimulus the library gained is evaluated, and only it"
    );

    // The content is the key: a curve held for the stimulus's old fields does
    // not answer for its new ones, which is what keeps a stimulus edited in the
    // Stimulus Library workspace from redrawing as its old shape.
    let clock = held(&app, "clock").id();
    app.state
        .model
        .workspace
        .content
        .stimulus_library
        .get_mut(clock)
        .expect("held")
        .params = "v2=3.3 pw=1u per=2u".to_owned();
    assert_eq!(
        ensure_minis(
            &mut cache,
            &library(&app),
            None,
            timing,
            &rspice_app_state::simulation::stimulus_realize::PreviewVariables::none()
        ),
        1,
        "the edited stimulus is evaluated again, and only it"
    );
}

/// Saving stores the waveform the instance already carries, and leaves the
/// instance following the new stimulus with the same drive.
#[test]
fn saving_stores_the_instance_waveform_and_leaves_it_following() {
    let (mut app, id) = fixture();
    let before = instance_of(&app, id);
    open_stimulus_link(
        &mut app.state.design.stimulus_link,
        &app.state.model,
        id,
        StimulusLinkMode::Save,
    )
    .expect("opens");
    assert_eq!(app.state.design.stimulus_link.name, "v1_pulse");
    app.state.design.stimulus_link.purpose = "bench clock".to_owned();

    let line = commit_save(&mut app.state, id).expect("the save commits");
    assert!(line.contains("v1_pulse"), "{line}");
    let held = held(&app, "v1_pulse");
    assert_eq!(held.purpose, "bench clock");
    assert_eq!(held.component_type(), ComponentType::VoltageSourcePulse);

    let component = instance_of(&app, id);
    assert_eq!(component.follows, Some(held.id()));
    let driven = app
        .state
        .model
        .workspace
        .content
        .stimulus_library
        .driven(&component)
        .into_owned();
    assert_eq!(
        rspice_app_state::state::parse_params_string(&driven.params),
        rspice_app_state::state::parse_params_string(&before.params),
        "the drive the source writes does not change"
    );
    assert_eq!(
        app.state.design.selected_stimulus_definition.as_deref(),
        Some("v1_pulse")
    );
}

/// Neither half of a save lands without the other.
///
/// The library goes first and comes back out if the instance refuses, because
/// the other order leaves a source following a stimulus the project does not
/// hold, over a save the reader was told had failed.
#[test]
fn a_refused_save_leaves_both_the_library_and_the_instance_as_they_were() {
    let (mut app, id) = fixture();
    open_stimulus_link(
        &mut app.state.design.stimulus_link,
        &app.state.model,
        id,
        StimulusLinkMode::Save,
    )
    .expect("opens");
    let held = app.state.model.workspace.content.stimulus_library.clone();

    // A name the library already holds is refused before anything moves.
    app.state.design.stimulus_link.name = "sensor_drive".to_owned();
    let refusal = commit_save(&mut app.state, id).expect_err("the name is taken");
    assert!(
        refusal.contains("already has a stimulus named 'sensor_drive'"),
        "{refusal}"
    );
    assert_eq!(app.state.model.workspace.content.stimulus_library, held);

    // An instance transaction the schematic refuses takes the stimulus back
    // out, so the two halves cannot land apart.
    app.state.design.stimulus_link.name = "v1_pulse".to_owned();
    app.state
        .model
        .schematic
        .begin_operation("a gesture already in flight");
    let refusal =
        commit_save(&mut app.state, id).expect_err("a pending gesture refuses a component edit");
    assert!(
        app.state
            .model
            .workspace
            .content
            .stimulus_library
            .by_name("v1_pulse")
            .is_none(),
        "the stimulus is withdrawn when the instance edit refuses: {refusal}"
    );
    assert_eq!(app.state.model.workspace.content.stimulus_library, held);
    assert_eq!(instance_of(&app, id).follows, None);
}

/// Saving a stimulus is a project edit, and the project says so.
///
/// The stimuli ride the project document rather than a sidecar, so the
/// lifecycle registry digests the library as its own document; without that an
/// edited library would move the saved file while every document read clean.
#[test]
fn a_save_leaves_the_project_with_unsaved_changes() {
    use crate::workbench::app_state::services_access::accept_loaded_project;
    use rspice_app_services::workbench::lifecycle::project_lifecycle::{
        ProjectDocumentId, dirty_documents, has_unsaved_changes, snapshot,
    };

    let (mut app, id) = fixture();
    let baseline = snapshot(&app.state).expect("the fixture project snapshots");
    accept_loaded_project(&mut app.state, baseline, None);
    assert!(
        !has_unsaved_changes(&app.state),
        "the fixture starts from an accepted baseline"
    );

    open_stimulus_link(
        &mut app.state.design.stimulus_link,
        &app.state.model,
        id,
        StimulusLinkMode::Save,
    )
    .expect("opens");
    commit_save(&mut app.state, id).expect("the save commits");

    assert!(has_unsaved_changes(&app.state));
    assert!(
        dirty_documents(&app.state).contains(&ProjectDocumentId::StimulusLibrary),
        "the library is its own document: {:?}",
        dirty_documents(&app.state)
    );
}

/// A name the netlist reader would not accept, and one the library already
/// holds, are both refused in the model's own words.
#[test]
fn the_save_name_is_refused_in_the_models_own_words() {
    let (app, id) = fixture();
    let component = instance_of(&app, id);

    let invalid = extract_refusal(&app.state.model, &component, "two words").expect("refused");
    assert!(
        invalid.contains("'two words' cannot be a stimulus name"),
        "{invalid}"
    );
    let duplicate = extract_refusal(&app.state.model, &component, "sensor_drive").expect("refused");
    assert!(
        duplicate.contains("This project already has a stimulus named 'sensor_drive'"),
        "{duplicate}"
    );
    assert!(extract_refusal(&app.state.model, &component, "v1_pulse").is_none());
}

/// Use refuses to open over a project with no stimuli, because a list with
/// nothing in it is a dialog that can only be cancelled.
#[test]
fn use_refuses_to_open_over_an_empty_library() {
    let mut app = RSpiceApp::test_instance();
    let id = app
        .state
        .model
        .schematic
        .add_component(ComponentType::VoltageSourcePulse, Point::new(40, 40));
    let refusal = open_stimulus_link(
        &mut app.state.design.stimulus_link,
        &app.state.model,
        id,
        StimulusLinkMode::Use,
    )
    .expect_err("there is nothing to use");
    assert!(refusal.contains("no voltage stimulus yet"), "{refusal}");
    assert!(!app.state.design.stimulus_link.open);
}

/// A save the model refuses leaves the dialog open with the refusal stated in
/// it, where the reader can change what it names; nothing is saved and the
/// sheet is as it was.
#[cfg(not(target_arch = "wasm32"))]
#[test]
fn a_failed_save_shows_its_reason_in_the_dialog() {
    let mut app = RSpiceApp::test_instance();
    let id = app
        .state
        .model
        .schematic
        .add_component(ComponentType::VoltageSourcePwlFile, Point::new(40, 40));
    let mut named = instance_of(&app, id);
    named.value = "missing_drive.csv".to_owned();
    named.params = String::new();
    app.state
        .model
        .edit_component_transaction(&instance_of(&app, id), named, "fixture file")
        .expect("the fixture edit commits");
    let before = instance_of(&app, id);
    open_stimulus_link(
        &mut app.state.design.stimulus_link,
        &app.state.model,
        id,
        StimulusLinkMode::Save,
    )
    .expect("opens");

    let ctx = egui::Context::default();
    themed(Mode::Dark).apply(&ctx);
    let frame = |app: &mut RSpiceApp, events: Vec<egui::Event>| {
        let input = egui::RawInput {
            screen_rect: Some(egui::Rect::from_min_size(
                egui::Pos2::ZERO,
                egui::vec2(1280.0, 800.0),
            )),
            events,
            ..egui::RawInput::default()
        };
        let output = ctx.run_headless(input, |ctx| {
            render_stimulus_link_dialog(ctx, &mut app.state);
        });
        let mut text = String::new();
        for clipped in &output.shapes {
            text_runs(&clipped.shape, &mut text);
        }
        text
    };
    frame(&mut app, Vec::new());
    frame(&mut app, Vec::new());
    frame(
        &mut app,
        vec![egui::Event::Key {
            key: egui::Key::Enter,
            physical_key: None,
            pressed: true,
            repeat: false,
            modifiers: egui::Modifiers::NONE,
        }],
    );
    let shown = frame(&mut app, Vec::new());

    assert!(
        app.state.design.stimulus_link.open,
        "a refused save leaves the dialog open"
    );
    assert!(
        shown.contains("missing_drive.csv cannot be stored"),
        "the refusal is not in the dialog: {shown}"
    );
    assert!(
        app.state
            .model
            .workspace
            .content
            .stimulus_library
            .is_empty(),
        "nothing was saved"
    );
    assert_eq!(instance_of(&app, id), before, "the sheet is as it was");
}

/// Every text run a shape paints, one per line.
#[cfg(not(target_arch = "wasm32"))]
fn text_runs(shape: &egui::epaint::Shape, into: &mut String) {
    match shape {
        egui::epaint::Shape::Text(painted) => {
            into.push_str(&painted.galley.job.text);
            into.push('\n');
        }
        egui::epaint::Shape::Vec(shapes) => {
            for shape in shapes {
                text_runs(shape, into);
            }
        }
        _ => {}
    }
}

/// Opening Use lands on the stimulus the instance already follows.
#[test]
fn use_opens_on_the_stimulus_the_instance_already_follows() {
    let (mut app, id) = fixture();
    let held = held(&app, "sensor_drive");
    commit_use(&mut app.state.model, &[id], &held).expect("used");

    open_stimulus_link(
        &mut app.state.design.stimulus_link,
        &app.state.model,
        id,
        StimulusLinkMode::Use,
    )
    .expect("opens");
    assert_eq!(
        app.state.design.stimulus_link.pick.as_deref(),
        Some("sensor_drive")
    );
    assert_eq!(app.state.design.stimulus_link.chip, "follows sensor_drive");
    assert!(!app.state.design.stimulus_link.missing);
}

/// Draw the dialog as the frame's step does, over the whole state.
fn render_stimulus_link_dialog(ctx: &egui::Context, state: &mut AppState) {
    rspice_app_design::workbench::app::dialogs::stimulus_link::render_stimulus_link_dialog(
        &mut state.design.stimulus_link,
        &mut state.design.selected_stimulus_definition,
        &mut state.model,
        &mut state.workbench,
        ctx,
    );
}

/// No axis label, readout or fact this dialog publishes is in exponent
/// notation. `3.00e-3` on a surface whose whole job is to say what a source
/// does was the defect that closed this class.
#[cfg(not(target_arch = "wasm32"))]
#[test]
fn nothing_the_dialog_paints_is_exponent_notation() {
    for scene in [
        Scene::Use(None),
        Scene::Use(Some("sensor_drive")),
        Scene::Use(Some("bias_rail")),
        Scene::Save(None),
    ] {
        let painted = painted(scene, egui::vec2(1024.0, 640.0), Mode::Dark);
        for run in painted.text.lines() {
            assert!(
                !is_exponent_notation(run),
                "{scene:?} painted {run:?} in exponent notation"
            );
        }
        assert!(
            painted.text.contains("mV") || painted.text.contains(" V"),
            "{scene:?} states no engineering unit at all: {}",
            painted.text
        );
    }
}

/// A pulse train the run holds five hundred cycles of is previewed over its
/// first two periods, as the editor fits it, both rows over that one span, and
/// the caption says which part of the run it is. Over the whole run it painted
/// a solid band.
#[cfg(not(target_arch = "wasm32"))]
#[test]
fn a_fast_source_is_previewed_over_its_first_periods() {
    let painted = painted(
        Scene::Use(Some("clock")),
        egui::vec2(1024.0, 640.0),
        Mode::Dark,
    );
    let runs = painted.text.lines().collect::<Vec<_>>();
    assert!(
        runs.iter()
            .any(|run| run.starts_with("Now \u{b7} Pulse \u{b7} first 4 ") && run.ends_with('s')),
        "the caption never said what part of the run it shows: {runs:?}"
    );
    assert!(
        runs.iter().any(|run| run.starts_with("TRAN 1 ms")),
        "the run's own window left the header: {runs:?}"
    );
    assert!(
        microsecond_ticks(&runs).contains(&4.0),
        "the time axis does not end at the span's end: {runs:?}"
    );
    assert!(
        runs.contains(&"TIME \u{b7} s"),
        "the time axis does not state its unit once, in its gutter: {runs:?}"
    );
    assert!(
        !runs.iter().any(|run| run.contains("envelope")),
        "a row was still drawn as a band: {runs:?}"
    );
}

/// A stimulus whose first edge comes long after the current source's whole
/// shape is previewed over a window that holds both: its edge is drawn, not a
/// flat line over the current source's first microseconds. The current
/// source is a clock that keeps running, so the window starts at the delay
/// and both rows are drawn as curves rather than a hundred cycles of a band.
#[cfg(not(target_arch = "wasm32"))]
#[test]
fn the_after_strip_shows_a_delayed_stimulus_first_edge() {
    let painted = painted(Scene::UseDelayed, egui::vec2(1024.0, 640.0), Mode::Dark);
    let runs = painted.text.lines().collect::<Vec<_>>();
    assert!(
        microsecond_ticks(&runs)
            .into_iter()
            .any(|tick| tick >= 100.0),
        "the time axis does not reach past the delayed edge: {runs:?}"
    );
    assert!(
        runs.iter().any(|run| run.contains("1.8 V")),
        "the after strip never reached its high level: {runs:?}"
    );
    assert!(
        !runs.iter().any(|run| run.contains("envelope")),
        "a row was drawn as a band: {runs:?}"
    );
}

/// The time axis' values in microseconds: plain numbers under the plot, as
/// the kit plot spells them, `4µ`.
#[cfg(not(target_arch = "wasm32"))]
fn microsecond_ticks(runs: &[&str]) -> Vec<f64> {
    runs.iter()
        .filter_map(|run| run.strip_suffix('\u{b5}')?.parse().ok())
        .collect()
}

/// Whether a painted run holds a number in exponent notation. Spelled out
/// rather than matched on `e-`, because a stimulus name like `sine-1` is not one.
#[cfg(not(target_arch = "wasm32"))]
fn is_exponent_notation(run: &str) -> bool {
    let bytes: Vec<char> = run.chars().collect();
    bytes.windows(3).any(|window| {
        window[0].is_ascii_digit()
            && (window[1] == 'e' || window[1] == 'E')
            && (window[2].is_ascii_digit() || window[2] == '-' || window[2] == '+')
    })
}

/// Lay one scene out and read back every run it painted.
#[cfg(not(target_arch = "wasm32"))]
fn painted(scene: Scene, screen: egui::Vec2, mode: Mode) -> Painted {
    fn walk(shape: &egui::epaint::Shape, clip: egui::Rect, into: &mut Painted, screen: egui::Vec2) {
        match shape {
            egui::epaint::Shape::Text(painted) => {
                let text = painted.galley.job.text.clone();
                into.text.push_str(&text);
                into.text.push('\n');
                into.runs.push((
                    text,
                    egui::Rect::from_min_size(painted.pos, painted.galley.size()),
                    clip,
                ));
            }
            egui::epaint::Shape::Rect(painted) => {
                let rect = painted.rect;
                if rect.width() < screen.x - 1.0 && rect.width() > into.surface.width() {
                    into.surface = rect;
                }
            }
            egui::epaint::Shape::Vec(shapes) => {
                for shape in shapes {
                    walk(shape, clip, into, screen);
                }
            }
            _ => {}
        }
    }

    let mut app = scene.open();
    let ctx = egui::Context::default();
    themed(mode).apply(&ctx);
    let input = || egui::RawInput {
        screen_rect: Some(egui::Rect::from_min_size(egui::Pos2::ZERO, screen)),
        ..egui::RawInput::default()
    };
    // Two passes: the first builds the font set and measures the surface, the
    // second lays out against both, which is when the runs are worth reading.
    let _ = ctx.run_headless(input(), |ctx| {
        render_stimulus_link_dialog(ctx, &mut app.state);
    });
    let output = ctx.run_headless(input(), |ctx| {
        render_stimulus_link_dialog(ctx, &mut app.state);
    });
    let mut painted = Painted {
        text: String::new(),
        runs: Vec::new(),
        surface: egui::Rect::NOTHING,
    };
    for clipped in &output.shapes {
        walk(&clipped.shape, clipped.clip_rect, &mut painted, screen);
    }
    assert!(
        painted.surface.width() > 400.0,
        "the dialog surface was not painted: {:?}",
        painted.surface
    );
    painted
}

pub(crate) fn definition(
    name: &str,
    kind: ComponentType,
    value: &str,
    params: &str,
) -> StimulusDefinition {
    let mut definition = StimulusDefinition::new(name, kind).expect("definition");
    definition.value = value.to_owned();
    definition.params = params.to_owned();
    definition
}

/// One sheet with a wired `PULSE` source and a library holding a `SIN`
/// stimulus of the same quantity and a current stimulus of the other.
pub(crate) fn fixture() -> (RSpiceApp, u64) {
    let mut app = RSpiceApp::test_instance();
    let id = app
        .state
        .model
        .schematic
        .add_component(ComponentType::VoltageSourcePulse, Point::new(40, 40));
    for held in [
        definition(
            "sensor_drive",
            ComponentType::VoltageSourceSin,
            "0",
            "va=3m freq=1k",
        ),
        definition("bias_rail", ComponentType::VoltageSource, "1.8", ""),
        definition("leak", ComponentType::CurrentSource, "1u", ""),
    ] {
        app.state
            .model
            .workspace
            .content
            .stimulus_library
            .insert(held)
            .expect("insert");
    }
    (app, id)
}

/// The fixture the list is judged on: five stimuli covering all three
/// fits, so every group is non-empty and every group is ordered.
pub(crate) fn wide_fixture() -> (RSpiceApp, u64) {
    let (mut app, id) = fixture();
    for held in [
        definition(
            "clock",
            ComponentType::VoltageSourcePulse,
            "0",
            "v2=1.8 pw=1u per=2u",
        ),
        definition(
            "probe_tone",
            ComponentType::CurrentSourceSin,
            "0",
            "ia=1u freq=10k",
        ),
    ] {
        app.state
            .model
            .workspace
            .content
            .stimulus_library
            .insert(held)
            .expect("insert");
    }
    (app, id)
}

pub(crate) fn instance_of(app: &RSpiceApp, id: u64) -> Component {
    app.state
        .model
        .schematic
        .document()
        .components
        .iter()
        .find(|component| component.id == id)
        .cloned()
        .expect("the fixture instance is on the sheet")
}

/// Which dialog, over which fixture, with what picked.
#[cfg(not(target_arch = "wasm32"))]
#[derive(Debug, Clone, Copy)]
enum Scene {
    /// Use over the five-stimulus library, with an optional pick.
    Use(Option<&'static str>),
    /// Use with a clock delayed by 100 µs added to the library and picked.
    UseDelayed,
    /// Save, optionally with a name the library already holds.
    Save(Option<&'static str>),
}

#[cfg(not(target_arch = "wasm32"))]
impl Scene {
    /// One app with this scene's dialog already open on it.
    fn open(self) -> RSpiceApp {
        let (mut app, id) = wide_fixture();
        // The placed pulse is a clock of its own: with its period left blank
        // it would fire once over the whole run.
        let mut clock = instance_of(&app, id);
        clock.params = format!("{} per=2u", clock.params).trim().to_owned();
        app.state
            .model
            .edit_component_transaction(&instance_of(&app, id), clock, "fixture period")
            .expect("the fixture edit commits");
        if matches!(self, Self::UseDelayed) {
            app.state
                .model
                .workspace
                .content
                .stimulus_library
                .insert(definition(
                    "late_clock",
                    ComponentType::VoltageSourcePulse,
                    "0",
                    "v2=1.8 td=100u pw=1u per=2u",
                ))
                .expect("insert");
        }
        let mode = match self {
            Self::Save(_) => StimulusLinkMode::Save,
            Self::Use(_) | Self::UseDelayed => StimulusLinkMode::Use,
        };
        open_stimulus_link(
            &mut app.state.design.stimulus_link,
            &app.state.model,
            id,
            mode,
        )
        .expect("opens");
        match self {
            Self::Use(pick) => app.state.design.stimulus_link.pick = pick.map(str::to_owned),
            Self::UseDelayed => {
                app.state.design.stimulus_link.pick = Some("late_clock".to_owned());
            }
            Self::Save(Some(name)) => {
                app.state.design.stimulus_link.name = name.to_owned();
            }
            _ => {}
        }
        app
    }
}

/// Everything one scene paints, and where.
#[cfg(not(target_arch = "wasm32"))]
struct Painted {
    text: String,
    /// Every painted run with the rectangle it occupies and the rectangle it
    /// was clipped to.
    runs: Vec<(String, egui::Rect, egui::Rect)>,
    /// The widest filled rectangle narrower than the viewport, which is the
    /// dialog's own surface. Read back rather than recomputed, so this stays a
    /// test of what was painted and not a second copy of the kit's geometry.
    surface: egui::Rect,
}

/// A theme in one mode, everything else as the product ships it.
#[cfg(not(target_arch = "wasm32"))]
fn themed(mode: Mode) -> rspice_app_workbench::ui::Theme {
    rspice_app_workbench::ui::Theme {
        mode,
        ..rspice_app_workbench::ui::Theme::default()
    }
}
