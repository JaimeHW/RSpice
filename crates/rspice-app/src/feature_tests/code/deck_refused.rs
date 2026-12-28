//! A deck Run refuses is said in Problems: the reason at the file and line it
//! is on, in place of what an earlier run of a deck reported.

use super::netlist_workflow::{Folder, app_with_deck};
use crate::feature_tests::replay::Replay;
use rspice_app_code::workbench::documents::netlist_document::edit_deck_file;
use rspice_app_state::workbench::app_state::diagnostic_store::listing::{RowStanding, listing};
use rspice_app_state::workbench::workspace::Workspace;
use rspice_app_workbench::workbench::framework::command_registry::ids;
use rspice_results::run::SimulationRunLifecycle;

/// The rows of Problems about a deck: each one's code, subject, place and
/// whether it is current.
fn rows(replay: &Replay) -> Vec<(String, String, String, bool)> {
    let listed = listing(&replay.app.state);
    (0..listed.len())
        .filter_map(|index| listed.row(index))
        .map(|row| {
            (
                row.code.to_owned(),
                row.subject.clone(),
                row.location.clone(),
                matches!(row.standing, RowStanding::Current),
            )
        })
        .collect()
}

fn row(code: &str, subject: &str, location: &str, current: bool) -> (String, String, String, bool) {
    (
        code.to_owned(),
        subject.to_owned(),
        location.to_owned(),
        current,
    )
}

fn edit(replay: &mut Replay, text: &str) {
    let state = &mut replay.app.state;
    assert!(edit_deck_file(
        &mut state.model,
        &mut state.code.netlist,
        text.to_owned()
    ));
}

/// A diode in an included file whose model nothing defines parses, so the
/// check of the deck finds nothing; Run refuses it, and Problems lists why at
/// the include and its own line, and opens it there. An edit of the include
/// leaves the row out of date, and the run that is then prepared takes it
/// away.
#[test]
fn a_refused_deck_is_listed_at_the_include_and_line_it_is_refused_for() {
    let folder = Folder::new();
    folder.write("load.inc", "* load\nD2 o 0 dload\n");
    let deck = folder.write(
        "amp.cir",
        "* amp\n.include load.inc\nV1 in 0 1\nR1 in o 1k\n.op\n.end\n",
    );
    let mut replay = Replay::of(app_with_deck(&deck));
    replay.app.state.workbench.activate(Workspace::Netlist);
    replay.frames(Vec::new());
    assert_eq!(rows(&replay), [], "the check of the deck finds nothing");

    replay.app.execute_command_key(ids::RUN_SIMULATION);
    replay.frames(Vec::new());

    assert_eq!(
        rows(&replay),
        [row("RUN-REFUSED", "load.inc", "line 2", true)]
    );
    let said = {
        let listed = listing(&replay.app.state);
        listed.row(0).expect("the row").message.to_owned()
    };
    assert!(said.contains("DLOAD"), "{said}");

    edit(&mut replay, "* load\n.model dload d\nD2 o 0 dload\n");
    replay.frames(Vec::new());
    assert_eq!(
        rows(&replay),
        [row("RUN-REFUSED", "load.inc", "line 2", false)],
        "the include has been edited since"
    );

    replay.app.execute_command_key(ids::CHECK_AND_NETLIST);
    replay.frames(Vec::new());
    assert_eq!(rows(&replay), [], "nothing stops the deck running now");
}

/// A deck that fails in a run and is then edited to name a model nothing
/// defines lists the model alone: what the run before reported was of the
/// deck as it was, and one cause is one row.
#[test]
fn a_refused_deck_takes_the_place_of_the_last_runs_failure() {
    let folder = Folder::new();
    let deck = folder.write(
        "loop.cir",
        "* loop\nV1 a 0 1\nV2 a 0 2\nR1 a 0 1k\n.op\n.end\n",
    );
    let mut replay = Replay::of(app_with_deck(&deck));
    replay.app.state.workbench.activate(Workspace::Netlist);
    replay.frames(Vec::new());
    replay.app.execute_command_key(ids::RUN_SIMULATION);
    let started = std::time::Instant::now();
    loop {
        replay.frame(Vec::new());
        let runs = &replay.app.state.model.simulation.retained.runs;
        if runs.first().is_some_and(|run| run.lifecycle.is_terminal()) {
            assert_eq!(runs[0].lifecycle, SimulationRunLifecycle::Failed);
            break;
        }
        assert!(
            started.elapsed() < std::time::Duration::from_secs(120),
            "the run ends"
        );
        std::thread::sleep(std::time::Duration::from_millis(5));
    }
    replay.frames(Vec::new());
    assert!(
        rows(&replay)
            .iter()
            .any(|(code, _, _, current)| code.starts_with("RUN-") && *current),
        "the failed run is listed: {:?}",
        rows(&replay)
    );

    edit(
        &mut replay,
        "* loop\nV1 a 0 1\nD1 a 0 dnone\nR1 a 0 1k\n.op\n.end\n",
    );
    replay.app.execute_command_key(ids::RUN_SIMULATION);
    replay.frames(Vec::new());

    let listed = rows(&replay);
    assert_eq!(listed.len(), 1, "one cause, one row: {listed:?}");
    let (_, _, location, current) = &listed[0];
    assert!(location.starts_with("line 3"), "{listed:?}");
    assert!(*current, "{listed:?}");
}

/// A deck that does not parse is refused for what its check already lists:
/// one row, though the refusal names no line and the check's finding does.
#[test]
fn a_deck_refused_for_what_its_check_lists_has_one_row() {
    let folder = Folder::new();
    let deck = folder.write(
        "coil.cir",
        "* coil\nV1 a 0 1\nR1 a 0 1k\nK1 L1 L2 0.5\n.op\n.end\n",
    );
    let mut replay = Replay::of(app_with_deck(&deck));
    replay.app.state.workbench.activate(Workspace::Netlist);
    replay.frames(Vec::new());
    let checked = rows(&replay);
    assert_eq!(checked.len(), 1, "{checked:?}");

    replay.app.execute_command_key(ids::RUN_SIMULATION);
    replay.frames(Vec::new());

    assert_eq!(rows(&replay), checked);
}
