//! A deck Run refuses is said in Problems: the reason at the file and line it
//! is on, in place of what an earlier run of a deck reported.

use super::netlist_workflow::{Folder, app_with_deck};
use crate::feature_tests::replay::Replay;
use rspice_app_code::workbench::documents::netlist_document::edit_deck_file;
use rspice_app_runs::simulation::manual_run::{PendingDeckRun, RunInclude};
use rspice_app_state::workbench::app_state::diagnostic_store::listing::{RowStanding, listing};
use rspice_app_state::workbench::workspace::Workspace;
use rspice_app_workbench::workbench::framework::command_registry::ids;
use rspice_core::netlist::NetlistSourceLocation;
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

/// Run the deck in front and draw frames until its run has failed.
fn run_to_failure(replay: &mut Replay) {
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
}

/// Follow the only row of Problems, and say what the editor tells of the line
/// it puts the caret on.
fn follow_the_row(replay: &mut Replay) -> (Option<String>, usize, String) {
    let route = {
        let listed = listing(&replay.app.state);
        assert_eq!(listed.len(), 1);
        let row = listed.row(0).expect("the row");
        row.route.clone().expect("the row leads somewhere")
    };
    replay.app.state.model.diagnostics.request_route(route);
    let ctx = replay.ctx().clone();
    crate::workbench::diagnostic_routes::apply_pending(&ctx, &mut replay.app);
    replay.frames(Vec::new());
    let controls = replay.frames(Vec::new());
    let netlist = &replay.app.state.code.netlist;
    // The editor says where the caret is, then what is wrong on its line.
    let marked = controls
        .iter()
        .filter_map(|control| control.description.rsplit_once("Editable. "))
        .map(|(_, said)| said);
    (
        netlist.front.include().map(str::to_owned),
        netlist.cursor_line,
        marked.collect(),
    )
}

/// A value that only the build of the circuit works out fails the run, not
/// its preparation. Each analysis of the deck stops at it: Problems has one
/// row, at the file and line of the card, which leads there, and the editor
/// marks the line until it is changed.
#[test]
fn a_run_that_a_card_stops_is_one_row_that_leads_to_the_card() {
    let folder = Folder::new();
    folder.write("load.inc", "* load\nR2 o 0 {2*rload}\n");
    let deck = folder.write(
        "amp.cir",
        "* amp\n.include load.inc\nV1 in 0 1\nR1 in o 1k\n.op\n.tran 1u 10u\n.end\n",
    );
    let mut replay = Replay::of(app_with_deck(&deck));
    replay.app.state.workbench.activate(Workspace::Netlist);
    replay.frames(Vec::new());
    assert_eq!(rows(&replay), [], "the check of the deck finds nothing");
    run_to_failure(&mut replay);

    assert_eq!(
        rows(&replay),
        [row("RUN-FAILED", "load.inc", "line 2", true)]
    );
    let said = {
        let listed = listing(&replay.app.state);
        listed.row(0).expect("the row").message.to_owned()
    };
    assert!(
        said.starts_with("The value of R2 could not be worked out") && said.contains("RLOAD"),
        "{said}"
    );
    let (include, line, marked) = follow_the_row(&mut replay);
    assert!(
        include.is_some_and(|path| path.ends_with("load.inc")),
        "the row opens the include"
    );
    assert_eq!(
        (line, marked.as_str()),
        (1, "error diagnostic on this line.")
    );

    edit(&mut replay, "* load\nR2 o 0 2k\n");
    let controls = replay.frames(Vec::new());
    assert!(
        !controls
            .iter()
            .any(|control| control.description.contains("diagnostic on this line")),
        "the line reads otherwise now"
    );

    // A failure said as a sentence begins with a capital, its file's name
    // too. A line of a file the run did not read is no line of the deck.
    let run = PendingDeckRun {
        deck: rspice_app_state::state::DeckId::new(),
        run: 1,
        text: "* amp\nR1 in o 1k\n".into(),
        includes: [RunInclude {
            path: "load.inc".into(),
            text: "* load\nR2 o 0 2k\n".into(),
        }]
        .into(),
    };
    let own = std::path::Path::new("amp.cir");
    let line = |sentence: &str| {
        let (place, said) = NetlistSourceLocation::leading(sentence).expect("a place");
        let stopped = run.stopped_at(&place, Some(own), said)?;
        Some((stopped.include.is_some(), stopped.text))
    };
    let deck_line = Some((false, "R1 in o 1k".to_owned()));
    assert_eq!(
        line("Load.inc:2: No value."),
        Some((true, "R2 o 0 2k".to_owned()))
    );
    assert_eq!(line("Line 2: No value."), deck_line);
    assert_eq!(line("Amp.cir:2: No value."), deck_line);
    assert_eq!(line("Other.inc:2: No value."), None);
}

fn edit(replay: &mut Replay, text: &str) {
    let state = &mut replay.app.state;
    assert!(edit_deck_file(
        &mut state.model,
        &mut state.code.netlist,
        text.to_owned()
    ));
}

/// A refusal names the card that reads the refused one as the page names any
/// line: by its file's name and its line in another file, by its line alone
/// in the same one. The deck's name is said once.
#[test]
fn a_refusal_names_what_reads_the_line_by_its_files_name_and_line() {
    let folder = Folder::new();
    folder.write(
        "stage.inc",
        "* stage\n.subckt cell a b\nR1 a b {2*rload}\n.ends\n",
    );
    for (name, body, row, notice) in [
        (
            "amp.cir",
            "* amp\n.include stage.inc\nV1 in 0 1\nX1 in 0 cell\n.op\n.end\n",
            "Undefined parameter: RLOAD, used by X1 in amp.cir, line 4",
            "stage.inc, line 3: Undefined parameter: RLOAD, used by X1 in amp.cir, line 4",
        ),
        (
            "one.cir",
            "* one\n.subckt cell a b\nR1 a b {2*rload}\n.ends\nV1 in 0 1\nX1 in 0 cell\n.op\n.end\n",
            "Undefined parameter: RLOAD, used by X1 on line 6",
            "one.cir, line 3: Undefined parameter: RLOAD, used by X1 on line 6",
        ),
    ] {
        let deck = folder.write(name, body);
        let mut replay = Replay::of(app_with_deck(&deck));
        replay.app.state.workbench.activate(Workspace::Netlist);
        replay.frames(Vec::new());
        replay.app.execute_command_key(ids::RUN_SIMULATION);
        replay.frames(Vec::new());
        {
            let listed = listing(&replay.app.state);
            assert_eq!(listed.row(0).expect("the row").message, row);
        }
        assert_eq!(
            super::notices_said(&mut replay.app),
            [("Deck did not run".to_owned(), notice.to_owned())]
        );
    }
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
    let (include, line, marked) = follow_the_row(&mut replay);
    assert!(include.is_some_and(|path| path.ends_with("load.inc")));
    assert_eq!(
        (line, marked.as_str()),
        (1, "error diagnostic on this line.")
    );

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
    run_to_failure(&mut replay);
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
