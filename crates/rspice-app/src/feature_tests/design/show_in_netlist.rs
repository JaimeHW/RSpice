//! Locating a schematic instance in the deck the project generates, run through the whole
//! application: the jump opens the code slot's netlist document.
//!
//! The jump reads the generated artifact's source map backwards, so these pin
//! what a caller is told when the deck cannot answer, that the card the caret
//! lands on is the instance's own, and that the round trip back through the
//! netlist returns the instance it started from.

use crate::workbench::app_state::AppState;
use rspice_app_state::state::ComponentType;
use rspice_app_state::state::Point;
use rspice_app_state::workbench::workspace::Workspace;

const DECK: &str = "show-in-netlist fixture\nV1 in 0 1\nR1 in out 1k\n+ tc1=0\n.op\n.end\n";

/// A project whose retained generated deck states two of its three instances,
/// with `R1` spread over a card and its continuation.
fn located_instance_state() -> (AppState, u64, u64, u64) {
    use rspice_app_state::state::{
        GeneratedArtifact, GeneratedProvenance, GeneratedSourceMapEntry, GenerationInput,
        NetlistDocument, NetlistDocumentId,
    };

    let mut state = AppState::default();
    let origin = Point::new(20, 20);
    let source_id = state
        .model
        .schematic
        .add_component(ComponentType::VoltageSource, origin);
    let load_id = state
        .model
        .schematic
        .add_component(ComponentType::Resistor, origin + Point::new(20, 0));
    let unmapped_id = state
        .model
        .schematic
        .add_component(ComponentType::Capacitor, origin + Point::new(40, 0));
    for (id, name) in [(source_id, "V1"), (load_id, "R1"), (unmapped_id, "C9")] {
        if let Some(component) = state
            .model
            .schematic
            .document_mut_for_test()
            .components
            .iter_mut()
            .find(|component| component.id == id)
        {
            component.name = name.to_owned();
        }
    }

    let view = state.model.workspace.content.active_view.key();
    let cell = format!(
        "{}/{}",
        state.model.workspace.content.active_view.library,
        state.model.workspace.content.active_view.cell
    );
    let entry = |line: usize, instance: &str, id: u64| {
        GeneratedSourceMapEntry::try_new(
            line,
            cell.clone(),
            view.clone(),
            Some(instance.to_owned()),
            Some(GeneratedSourceMapEntry::component_identity_for(&view, id)),
        )
        .expect("mapping")
    };
    let digest = rspice_app_state::state::content_digest("show-in-netlist-input");
    let artifact = GeneratedArtifact::try_from_utf8(
        GeneratedProvenance::try_new(
            "rspice-show-in-netlist-test",
            GenerationInput::new(rspice_app_state::product::ObjectRevision::INITIAL, digest),
        )
        .expect("provenance"),
        DECK.as_bytes().to_vec(),
        Vec::new(),
        vec![
            entry(2, "V1", source_id),
            entry(3, "R1", load_id),
            entry(4, "R1", load_id),
        ],
    )
    .expect("artifact");

    state.model.netlist_artifacts.generated_source = DECK.to_owned();
    state.model.netlist_artifacts.generated_document = Some(
        NetlistDocument::from_generated(NetlistDocumentId::new(), artifact).expect("document"),
    );
    state.model.netlist_artifacts.generated_input_digest = Some(digest);
    state
        .model
        .netlist_artifacts
        .current_generation_input_digest = Some(digest);
    // The engineer is looking at their own deck, so the jump has a document
    // transition to make rather than a no-op reactivation to skip.
    state.code.netlist.front =
        rspice_app_code::workbench::documents::netlist_document::NetlistTab::Deck(
            rspice_app_state::state::DeckId::new(),
        );
    state.code.netlist.active_document_initialized = true;
    (state, source_id, load_id, unmapped_id)
}

fn prompt(state: &AppState) -> &str {
    state.prompt_text().unwrap_or_default()
}

/// A block has to say which of the three things is missing. One generic
/// "unavailable" is what makes an engineer regenerate a deck that was never
/// the problem.
#[test]
fn locating_an_instance_reports_the_exact_reason_it_cannot_be_located() {
    let (mut state, source_id, load_id, unmapped_id) = located_instance_state();

    assert_eq!(
        state.model.selected_instance_generated_line().err(),
        Some("select one instance or one net")
    );

    state
        .model
        .schematic
        .session
        .editor
        .selection
        .select_only_component(source_id);
    assert_eq!(state.model.selected_instance_generated_line().err(), None);

    // The instance's own card is the first of its lines, never the
    // continuation the map also carries.
    state
        .model
        .schematic
        .session
        .editor
        .selection
        .select_only_component(load_id);
    state.show_selected_instance_in_netlist();
    assert_eq!(state.code.netlist.requested_line, Some(3));

    state
        .model
        .schematic
        .session
        .editor
        .selection
        .select_only_component(unmapped_id);
    assert_eq!(
        state.model.selected_instance_generated_line().err(),
        Some("no netlist line for this instance")
    );

    state
        .model
        .schematic
        .session
        .editor
        .selection
        .select_component(load_id);
    assert_eq!(
        state.model.selected_instance_generated_line().err(),
        Some("select one instance or one net")
    );

    state
        .model
        .schematic
        .session
        .editor
        .selection
        .select_only_component(source_id);
    state.model.netlist_artifacts.generated_document = None;
    state.model.netlist_artifacts.generated_source.clear();
    assert_eq!(
        state.model.selected_instance_generated_line().err(),
        Some("the design's netlist could not be generated")
    );
}

/// One gesture, one transaction: the workspace, the document and the caret
/// move together. Any of the three left behind shows the engineer a deck that
/// is not the one their instance is in.
#[test]
fn showing_an_instance_opens_the_generated_primary_at_its_card() {
    let (mut state, _, load_id, _) = located_instance_state();
    state
        .model
        .schematic
        .session
        .editor
        .selection
        .select_only_component(load_id);

    state.show_selected_instance_in_netlist();

    assert_eq!(state.workbench.workspace, Workspace::Netlist);
    assert_eq!(
        state.code.netlist.front.root_kind(),
        rspice_app_code::workbench::documents::netlist_document::NetlistRoot::Generated
    );
    assert!(state.code.netlist.front.include().is_none());
    assert_eq!(state.model.simulation.source.netlist_content, DECK);
    // The outline and the source-mapping panel both read the active line, so
    // the caret request and the cursor have to agree about which card it is.
    assert_eq!(state.code.netlist.requested_line, Some(3));
    assert_eq!(state.code.netlist.cursor_line, 2);
    assert_eq!(
        prompt(&state),
        "Instance R1 is on line 3 of the generated netlist."
    );
}

/// A stale deck still resolves — it is what the project last generated — but
/// the announcement has to say the line came from one, because regeneration
/// can move the card out from under the caret.
#[test]
fn showing_an_instance_from_a_stale_deck_says_so_without_blocking_the_jump() {
    let (mut state, source_id, _, _) = located_instance_state();
    state
        .model
        .schematic
        .session
        .editor
        .selection
        .select_only_component(source_id);
    state
        .model
        .netlist_artifacts
        .current_generation_input_digest =
        Some(rspice_app_state::state::content_digest("edited-schematic"));

    assert_eq!(state.model.selected_instance_generated_line().err(), None);
    state.show_selected_instance_in_netlist();

    assert_eq!(state.code.netlist.requested_line, Some(2));
    assert_eq!(
        prompt(&state),
        "Instance V1 is on line 2 of the generated netlist, which is older than the schematic; the line may move when the netlist is generated again."
    );
}

/// Schematic to netlist and back has to land on the instance it started from.
/// The forward jump and the navigator's reveal read the same map, so a round
/// trip that moves the selection means the two disagree about the identity.
#[test]
fn the_round_trip_through_the_generated_deck_selects_the_same_instance() {
    let (mut state, _, load_id, _) = located_instance_state();
    state
        .model
        .schematic
        .session
        .editor
        .selection
        .select_only_component(load_id);

    state.show_selected_instance_in_netlist();
    assert_eq!(
        state
            .model
            .schematic
            .session
            .editor
            .selection
            .single_component(),
        Some(load_id)
    );

    // Reading the selection back the way the navigator's source-mapping panel
    // does: the active line, its map entry, and the component it names.
    let active_line = state.code.netlist.cursor_line.saturating_add(1);
    let revealed = state
        .model
        .netlist_artifacts
        .generated_document
        .as_ref()
        .and_then(rspice_app_state::state::NetlistDocument::generated_artifact)
        .and_then(|artifact| artifact.source_map_entry(active_line))
        .and_then(rspice_app_state::state::GeneratedSourceMapEntry::component_id)
        .expect("the active line names a component");
    assert_eq!(revealed, load_id);

    state.model.schematic.session.editor.selection.clear();
    state
        .model
        .schematic
        .session
        .editor
        .selection
        .select_component(revealed);
    assert_eq!(
        state
            .model
            .schematic
            .session
            .editor
            .selection
            .single_component(),
        Some(load_id)
    );
    assert_eq!(state.model.selected_instance_generated_line().err(), None);
}

/// Show in Netlist pressed while the deck is being built away from the
/// frame opens the Netlist page at once and puts the caret on the
/// instance's card in the frame after the build answers.
#[test]
fn an_instance_shown_while_its_deck_is_built_is_shown_once_it_is() {
    use crate::workbench::RSpiceApp;
    use crate::workbench::app::veriloga_design_tests::{DESKTOP, frame, themed_context};
    use rspice_app_code::workbench::code::commands::SourceCommand;

    let mut app = RSpiceApp::test_instance();
    app.state.workbench.workspace = Workspace::Design;
    app.state.open_project_session();
    app.state.code.generated.inline = false;
    let resistor = app
        .state
        .model
        .schematic
        .add_component(ComponentType::Resistor, Point::new(20, 20));
    app.state.sync_active_schematic_to_workspace();
    app.state
        .model
        .schematic
        .session
        .editor
        .selection
        .select_only_component(resistor);
    app.execute_command_key(SourceCommand::ShowInNetlist.key());
    assert_eq!(app.state.workbench.workspace, Workspace::Netlist);
    assert_eq!(
        app.state.code.netlist.requested_line, None,
        "the deck is not built yet"
    );

    app.state.code.generated.wait_for_generated_deck();
    let ctx = themed_context();
    frame(&ctx, &mut app, DESKTOP);
    frame(&ctx, &mut app, DESKTOP);
    // The page drawn in the frame of the reveal has taken the line it was
    // asked to scroll to; the caret stays where it was put.
    let card = app
        .state
        .model
        .netlist_artifacts
        .generated_source
        .lines()
        .nth(app.state.code.netlist.cursor_line)
        .unwrap_or_default()
        .to_owned();
    assert!(card.starts_with("R1 "), "the caret is on R1's card: {card}");
    assert!(
        !prompt(&app.state).contains("stale"),
        "{}",
        prompt(&app.state)
    );
}

/// The jump answers from the netlist of the design as it stands, generated
/// when the jump is taken. An instance placed after the deck was last
/// generated is found at its own card, and the announcement does not call
/// the deck stale.
#[test]
fn an_instance_placed_after_the_last_generation_is_shown_at_its_own_card() {
    use crate::workbench::RSpiceApp;
    use rspice_app_code::workbench::code::commands::SourceCommand;
    use rspice_app_workbench::workbench::framework::command_registry::CommandAvailability;

    let mut app = RSpiceApp::test_instance();
    app.state.workbench.workspace = Workspace::Design;
    app.state.open_project_session();
    let first = app
        .state
        .model
        .schematic
        .add_component(ComponentType::Resistor, Point::new(20, 20));
    app.state.sync_active_schematic_to_workspace();
    app.state
        .model
        .schematic
        .session
        .editor
        .selection
        .select_only_component(first);
    app.execute_command_key(SourceCommand::ShowInNetlist.key());
    assert_eq!(
        app.state.workbench.workspace,
        Workspace::Netlist,
        "the first jump generates the deck it reads"
    );

    app.state.workbench.activate(Workspace::Design);
    let placed = app
        .state
        .model
        .schematic
        .add_component(ComponentType::Capacitor, Point::new(120, 20));
    app.state.sync_active_schematic_to_workspace();
    app.state
        .model
        .schematic
        .session
        .editor
        .selection
        .select_only_component(placed);
    assert_eq!(
        app.command_availability(SourceCommand::ShowInNetlist.key()),
        CommandAvailability::Available,
        "a deck older than the instance is no reason to refuse the jump"
    );
    app.execute_command_key(SourceCommand::ShowInNetlist.key());

    assert_eq!(app.state.workbench.workspace, Workspace::Netlist);
    let name = app
        .state
        .model
        .schematic
        .document()
        .components
        .iter()
        .find(|component| component.id == placed)
        .map(|component| component.name.clone())
        .expect("the placed capacitor");
    let line = app
        .state
        .code
        .netlist
        .requested_line
        .expect("the caret is asked for the card");
    let card = app
        .state
        .model
        .netlist_artifacts
        .generated_source
        .lines()
        .nth(line - 1)
        .unwrap_or_default()
        .to_owned();
    assert!(
        card.starts_with(&format!("{name} ")),
        "the caret is on {name}'s own card: {card}"
    );
    assert!(
        !prompt(&app.state).contains("stale"),
        "the deck was generated for this jump: {}",
        prompt(&app.state)
    );
}
