//! The stimulus browser and its inspector drawn through the design context a
//! whole application lends: the rows, the scope, the footer and the sources
//! that follow a stimulus.

use crate::workbench::{AppState, RSpiceApp};
use rspice_app_design::workbench::design::inspector::stimulus as inspector_dock;
use rspice_app_design::workbench::design::navigator::stimulus::tests::NAVIGATOR;
use rspice_app_design::workbench::design::navigator::stimulus::*;
use rspice_app_design::workbench::docks::navigator::stimulus_browser_state::StimulusScope;
use rspice_app_state::state::stimulus_library::definition::StimulusFamily;
use rspice_app_state::state::stimulus_library::fixtures;
use rspice_app_state::state::{Component, Point};
use rspice_app_state::workbench::workspace::Workspace;

/// The mockup's fourteen stimuli, with nothing following them, in the workspace
/// whose navigator lists them.
pub(super) fn library(state: &mut AppState) {
    state.model.workspace.content.stimulus_library = fixtures::library();
    state.workbench.activate(Workspace::Stimulus);
    state.design.selected_stimulus_definition = Some("sensor_diff_1k".to_owned());
}

/// The inspector's own width at the same fit.
const INSPECTOR: egui::Vec2 = egui::vec2(300.0, 640.0);

/// Lay one dock out and read back everything it announced.
fn announced(size: egui::Vec2, mut pass: impl FnMut(&mut egui::Ui)) -> Vec<String> {
    let ctx = egui::Context::default();
    rspice_app_workbench::ui::Theme::default().apply(&ctx);
    ctx.enable_accesskit();
    // Two passes: the first builds the font set and the caches the rows read,
    // the second lays out against both.
    let input = || egui::RawInput {
        screen_rect: Some(egui::Rect::from_min_size(egui::Pos2::ZERO, size)),
        ..Default::default()
    };
    let _ = ctx.run_ui(input(), |ctx| {
        egui::CentralPanel::default().show(ctx, |ui| pass(ui));
    });
    let output = ctx.run_ui(input(), |ctx| {
        egui::CentralPanel::default().show(ctx, |ui| pass(ui));
    });
    output
        .platform_output
        .accesskit_update
        .expect("AccessKit tree")
        .nodes
        .into_iter()
        .flat_map(|(_, node)| {
            [
                node.label().map(str::to_owned),
                node.value().map(str::to_owned),
            ]
        })
        .flatten()
        .collect()
}

/// Everything the browser announces for this state.
fn browser(app: &mut RSpiceApp) -> Vec<String> {
    announced(NAVIGATOR, |ui| show(ui, &mut app.design_cx()))
}

/// Everything the inspector announces for this state.
fn inspector(app: &mut RSpiceApp) -> Vec<String> {
    announced(INSPECTOR, |ui| {
        inspector_dock::show(ui, &mut app.design_cx())
    })
}

/// The fixture library's stimulus called `name`.
fn held(
    state: &AppState,
    name: &str,
) -> rspice_app_state::state::stimulus_library::definition::StimulusDefinition {
    state
        .model
        .workspace
        .content
        .stimulus_library
        .by_name(name)
        .cloned()
        .expect("the fixture library holds it")
}

/// One placed source following `definition`.
fn follow(state: &mut AppState, id: u64, reference: &str, definition: &str) {
    let held = held(state, definition);
    let mut component = Component::new(id, held.component_type(), Point::new(4 + id as i32, 4));
    component.name = reference.to_owned();
    held.use_on(&mut component).expect("use");
    state
        .model
        .schematic
        .document_mut_for_test()
        .components
        .push(component);
}

/// Every definition is under the heading of the family it realizes, and a
/// family the library does not use gets no heading at all.
#[test]
fn definitions_are_grouped_under_the_family_they_realize() {
    let mut app = RSpiceApp::test_instance();
    library(&mut app.state);
    let published = browser(&mut app);

    for family in ["SIN", "PULSE", "PWL", "EXP", "AM", "SFFM", "PAT", "TRNOISE"] {
        assert!(
            published.iter().any(|run| run.starts_with(family)),
            "{family} has no heading: {published:?}"
        );
    }
    // The fixtures author no AC definition, so nothing claims the heading.
    assert!(
        !published.iter().any(|run| run.starts_with("AC \u{b7}")),
        "an unused family was headed anyway: {published:?}"
    );
    for name in fixtures::names() {
        assert!(
            published.iter().any(|run| run.starts_with(name)),
            "{name} has no row: {published:?}"
        );
    }
}

/// A row announces its name and its meta column together: the key figure and
/// how many placed sources use the definition are the whole of what tells two
/// definitions of one family apart, and a reader working by ear is owed them.
///
/// In words: "→1" needed the tooltip to decode.
#[test]
fn a_row_announces_its_meta_beside_its_name() {
    let mut app = RSpiceApp::test_instance();
    library(&mut app.state);
    follow(&mut app.state, 1, "V1", "bridge_cal_step");
    let published = browser(&mut app);

    assert!(
        published
            .iter()
            .any(|run| run == "bridge_cal_step, PER 1 ms \u{b7} 1 use"),
        "the meta column never reached AccessKit: {published:?}"
    );
    // A current source says so in front of its figure; a voltage source does
    // not, because it is the ordinary case.
    assert!(
        published
            .iter()
            .any(|run| run.starts_with("load_step_50u, I \u{b7} PER 5 ms")),
        "a current definition did not state its quantity: {published:?}"
    );
}

/// The scope counts the library rather than the listing, and narrowing to
/// In use leaves exactly the stimuli something follows.
#[test]
fn the_scope_counts_the_library_and_narrows_the_tree() {
    let mut app = RSpiceApp::test_instance();
    library(&mut app.state);
    follow(&mut app.state, 1, "V1", "bridge_cal_step");
    follow(&mut app.state, 2, "V2", "vdd_operate");

    for (scope, stated) in [
        (StimulusScope::All, "All 14"),
        (StimulusScope::InUse, "In use 2"),
        (StimulusScope::Unused, "Unused 12"),
    ] {
        app.state.design.stimulus_browser.scope = scope;
        let published = browser(&mut app);
        assert!(
            published.iter().any(|run| run == stated),
            "the scope does not say {stated:?}: {published:?}"
        );
    }

    app.state.design.stimulus_browser.scope = StimulusScope::InUse;
    let published = browser(&mut app);
    assert!(
        published
            .iter()
            .any(|run| run.starts_with("bridge_cal_step"))
    );
    assert!(
        !published.iter().any(|run| run.starts_with("emi_am_150k")),
        "an unused stimulus survived the In use scope: {published:?}"
    );
}

/// A filter opens every group it leaves standing: a reader who typed a name
/// and was shown a closed heading would read it as no match at all.
#[test]
fn a_filter_shows_its_matches_expanded_even_where_the_group_was_folded() {
    let mut app = RSpiceApp::test_instance();
    library(&mut app.state);
    app.state
        .workbench
        .navigator_trees
        .for_workspace(Workspace::Stimulus)
        .toggle(folded_node(StimulusFamily::Am));
    assert!(
        !browser(&mut app)
            .iter()
            .any(|run| run.starts_with("emi_am_150k")),
        "a folded group still listed its definitions"
    );

    app.state.workbench.set_navigator_filter("emi");
    let published = browser(&mut app);
    assert!(
        published.iter().any(|run| run.starts_with("emi_am_150k")),
        "the filter's match stayed folded: {published:?}"
    );
}

/// An empty library and a filter that matched nothing are different facts.
/// The filter's offers the press that undoes it; the empty library's New is
/// the centre's, so the list says only that it is empty.
#[test]
fn an_unauthored_library_and_a_filter_that_matched_nothing_read_differently() {
    let mut empty = RSpiceApp::test_instance();
    let published = browser(&mut empty);
    assert!(published.contains(&"This project has no stimulus definitions".to_owned()));
    assert!(
        !published.iter().any(|run| run.starts_with("New")),
        "the list offered a second New: {published:?}"
    );

    let mut filtered = RSpiceApp::test_instance();
    library(&mut filtered.state);
    // Typed with the list already showing the open stimulus: a filter that
    // hides the stimulus the reader has just arrived at lets go of it.
    let _ = browser(&mut filtered);
    filtered
        .state
        .workbench
        .set_navigator_filter("nothing_matches_this");
    let published = browser(&mut filtered);
    assert!(published.contains(&"No definition matches this filter".to_owned()));
    assert!(published.contains(&"Clear filters".to_owned()));
    assert!(!published.contains(&"This project has no stimulus definitions".to_owned()));
}

/// The footer band states what the reader has to act on: what the audit found.
///
/// It used to be permanent, and in a new or healthy project carried only "no
/// adopters · 0 E · 0 W": thirty pixels reporting the absence of a problem,
/// in compiler shorthand, under a count of placed sources nobody acts on.
#[test]
fn the_footer_states_only_what_the_library_needs_acting_on() {
    let mut app = RSpiceApp::test_instance();
    library(&mut app.state);
    follow(&mut app.state, 1, "V1", "bridge_cal_step");
    follow(&mut app.state, 2, "V2", "bridge_cal_step");
    // A zero rise time is outside the field's range and a pulse longer than
    // its period is a likely mistake. The seeded library has neither: a plain
    // remark about a field is a note, and a note is nothing to act on.
    app.state.design.selected_stimulus_definition = Some("bridge_cal_step".to_owned());
    let id = held(&app.state, "load_step_50u").id();
    app.state
        .model
        .workspace
        .content
        .stimulus_library
        .get_mut(id)
        .expect("held")
        .params = "i2=50u td=1m tr=0 tf=100n pw=6m per=5m".to_owned();

    app.state.design.stimulus_browser.scope = StimulusScope::InUse;
    let published = browser(&mut app);
    assert!(
        published.iter().any(|run| run == "In use 1"),
        "the scope counts stimuli: {published:?}"
    );
    // The band carries the audit alone, in words rather than in "0 E · 4 W".
    assert!(
        published.iter().any(|run| run
            .strip_suffix(" problems")
            .is_some_and(|count| count.parse::<usize>().is_ok_and(|count| count > 1))),
        "the footer did not state the library's findings: {published:?}"
    );
    for absent in ["adopter", " E \u{b7} "] {
        assert!(
            !published.iter().any(|run| run.contains(absent)),
            "the footer counts no users and talks no shorthand, \
             and said {absent:?}: {published:?}"
        );
    }
}

/// The engine is asked for a definition's waveform once, not once per frame.
///
/// A fourteen row library evaluated per frame is fourteen engine parses and
/// nearly nine hundred sample steps for every pointer move, and nothing about
/// the drawing would show it.
#[test]
fn the_minis_are_evaluated_once_across_two_frames() {
    let mut app = RSpiceApp::test_instance();
    library(&mut app.state);
    let _ = browser(&mut app);
    let after_first = app.state.design.stimulus_browser.evaluations();
    assert_eq!(
        after_first, 14,
        "every fixture definition should have been evaluated exactly once"
    );

    let _ = browser(&mut app);
    let _ = browser(&mut app);
    assert_eq!(
        app.state.design.stimulus_browser.evaluations(),
        after_first,
        "a frame that changed nothing asked the engine again"
    );

    // The stimulus's content is the cache key, so an edited stimulus's row
    // redraws rather than showing the picture it had.
    let id = held(&app.state, "sensor_diff_1k").id();
    app.state
        .model
        .workspace
        .content
        .stimulus_library
        .get_mut(id)
        .expect("held")
        .params = "va=9m freq=1k".to_owned();
    let _ = browser(&mut app);
    assert_eq!(
        app.state.design.stimulus_browser.evaluations(),
        after_first + 1,
        "an edited stimulus did not re-evaluate its mini"
    );
}

/// A mini is drawn at the plan's timing, so a changed transient draws every
/// one again; and a stimulus the library no longer holds keeps no picture.
#[test]
fn the_minis_follow_the_plan_timing_and_forget_a_deleted_stimulus() {
    use rspice_app_state::simulation::stimulus_realize::PreviewTiming;

    let mut app = RSpiceApp::test_instance();
    library(&mut app.state);
    let gone = held(&app.state, "sensor_diff_1k");
    let timing = PreviewTiming::default();
    let longer = PreviewTiming {
        tstop: timing.tstop * 10.0,
        ..timing
    };
    let library = app.state.model.workspace.content.stimulus_library.clone();
    let browser = &mut app.state.design.stimulus_browser;
    browser.minis(
        &library,
        None,
        timing,
        &rspice_app_state::simulation::stimulus_realize::PreviewVariables::none(),
    );
    let first = browser.evaluations();
    browser.minis(
        &library,
        None,
        longer,
        &rspice_app_state::simulation::stimulus_realize::PreviewVariables::none(),
    );
    assert_eq!(
        browser.evaluations(),
        first * 2,
        "a changed transient did not draw every mini again"
    );

    app.state
        .model
        .delete_stimulus(gone.id())
        .expect("nothing follows it");
    let library = app.state.model.workspace.content.stimulus_library.clone();
    let browser = &mut app.state.design.stimulus_browser;
    assert_eq!(
        browser
            .minis(
                &library,
                None,
                longer,
                &rspice_app_state::simulation::stimulus_realize::PreviewVariables::none()
            )
            .len(),
        13
    );
    assert!(
        browser.mini(&gone).is_none(),
        "a deleted stimulus kept its picture"
    );
}

/// A definition the engine can step through holds a curve, a noise train
/// included, drawn as the one realisation a run of it would play; one it
/// cannot draw, because it reads a variable the active test does not define,
/// holds the refusal, which is what the row paints a mark for instead of a
/// line.
#[test]
fn a_row_holds_a_curve_for_every_shape_the_test_can_draw_and_a_refusal_otherwise() {
    use rspice_app_state::simulation::stimulus_realize::WaveformTrace;

    let mut app = RSpiceApp::test_instance();
    library(&mut app.state);
    let _ = browser(&mut app);
    let browser_state = &app.state.design.stimulus_browser;

    let sine = browser_state
        .mini(&held(&app.state, "sensor_diff_1k"))
        .expect("the sine was evaluated");
    assert!(
        matches!(sine, Ok(WaveformTrace::Curve(samples)) if samples.len() > 8),
        "the sine has no curve to draw"
    );
    let noise = browser_state
        .mini(&held(&app.state, "supply_trnoise"))
        .expect("the noise train was evaluated");
    assert!(
        matches!(noise, Ok(WaveformTrace::Curve(samples)) if samples.len() > 8),
        "the noise train has no realisation to draw: {noise:?}"
    );
    let undefined = browser_state
        .mini(&held(&app.state, "vref_mid"))
        .expect("the level was evaluated");
    assert!(
        matches!(undefined, Err(why) if why.contains("VCM_REF")),
        "a level the test cannot resolve drew as if it could: {undefined:?}"
    );
}

/// The inspector lists every source that follows the stimulus and offers
/// the verbs each can carry.
#[test]
fn the_inspector_cards_every_source_that_follows_the_stimulus() {
    let mut app = RSpiceApp::test_instance();
    library(&mut app.state);
    app.state.design.selected_stimulus_definition = Some("bridge_cal_step".to_owned());
    follow(&mut app.state, 1, "V1", "bridge_cal_step");
    follow(&mut app.state, 2, "V2", "bridge_cal_step");
    let published = inspector(&mut app);

    assert!(
        published.contains(&"Used by, 2".to_owned()),
        "{published:?}"
    );
    // Each is named with the schematic it is drawn in: the list is the
    // project's, not the sheet's.
    for reference in ["V1", "V2"] {
        let named = format!("{reference} \u{b7} ");
        assert!(
            published.iter().any(|run| run.starts_with(&named)),
            "{reference} has no entry: {published:?}"
        );
    }
    assert!(published.contains(&"Show in schematic".to_owned()));
    assert!(published.contains(&"Properties\u{2026}".to_owned()));
}

/// A stimulus nothing follows states that, rather than heading an empty list
/// or explaining how following works.
#[test]
fn the_inspector_says_the_stimulus_is_unused_when_nothing_follows_it() {
    let mut app = RSpiceApp::test_instance();
    library(&mut app.state);
    let published = inspector(&mut app);

    assert!(
        published.contains(&"Used by, 0".to_owned()),
        "{published:?}"
    );
    assert!(
        published.contains(&"No source in this project follows it".to_owned()),
        "{published:?}"
    );
}

/// The inspector is the definition's world, not a reference card.
///
/// It used to carry an "Engine contract · PULSE" section describing an empty
/// specimen of the family — a card this project does not hold — over "Edit
/// impact", whose four rows restated the Adopters count, the two button
/// tooltips and a constant about frozen manifests.
#[test]
fn the_inspector_drops_the_family_reference_and_the_edit_impact_block() {
    let mut app = RSpiceApp::test_instance();
    library(&mut app.state);
    app.state.design.selected_stimulus_definition = Some("bridge_cal_step".to_owned());
    let published = inspector(&mut app);

    for absent in [
        "Engine contract",
        "Edit impact",
        "Read by",
        "On apply",
        "Frozen manifests",
        "Owner",
        "Stored",
    ] {
        assert!(
            !published.iter().any(|run| run.starts_with(absent)),
            "{absent:?} is still on the panel: {published:?}"
        );
    }
    // What is left is who uses it and what it is for.
    for present in ["Used by, 0", "Notes"] {
        assert!(
            published.iter().any(|run| run.starts_with(present)),
            "{present:?} left with it: {published:?}"
        );
    }
}

/// With nothing selected the inspector says so, and heads no section over
/// nothing.
#[test]
fn the_inspector_says_when_no_stimulus_is_selected() {
    let mut app = RSpiceApp::test_instance();
    library(&mut app.state);
    app.state.design.selected_stimulus_definition = None;
    let published = inspector(&mut app);
    assert!(
        published.contains(&"No stimulus is selected".to_owned()),
        "{published:?}"
    );
    assert!(
        !published.iter().any(|run| run.starts_with("Used by")),
        "a section was headed over nothing: {published:?}"
    );
}
