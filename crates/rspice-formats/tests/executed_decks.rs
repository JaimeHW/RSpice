//! The decks a run's points solved, saved in a project file and opened again.
#![cfg(feature = "project-results")]

use rspice_formats::project_results::{
    ProjectExecutedDecks, ProjectSimulationResults, ProjectSimulationResultsData,
    RestoredProjectSimulationResults,
};
use rspice_results::analysis_result::AnalysisResult;
use rspice_results::deck_text::DeckText;
use rspice_results::executed_deck::{
    DeckReading, ExecutedDeck, ExecutedDeckArchive, ExecutedDeckPoint,
};
use serde_json::{Value, json};

const RUNS: [u64; 2] = [1, 2];

/// A Monte Carlo run of `count` trials on a 20 kB netlist: each trial sets
/// one parameter of the text they share and adds a line at its end.
fn trials(run_id: u64, count: usize) -> ExecutedDeck {
    let source = "pack rspice-cmos 3.0.0";
    let head = format!("run {run_id}\n* RSpice model source: {source}\n");
    let drawn = ".param r=1k";
    let resistors: String = (0..1000)
        .map(|at| format!("R{at} n{at} 0 {{r}} ; \u{b5}\n"))
        .collect();
    let shared = DeckText::whole(format!("{head}{drawn}\n{resistors}.end\n"));
    let end = shared.shared().len() - ".end\n".len();
    ExecutedDeck {
        run_id,
        points: (0..count)
            .map(|trial| {
                let mut deck = shared.clone();
                deck.replace(end..end, format!(".options seed={trial}\n"));
                let at = head.len()..head.len() + drawn.len();
                deck.replace(at, format!(".param r={}", 1000 + trial));
                ExecutedDeckPoint::new(format!("trial {trial}"), deck, vec![source.to_owned()])
            })
            .collect(),
    }
}

fn kept(count: usize) -> ExecutedDeckArchive {
    let mut archive = ExecutedDeckArchive::default();
    for run_id in RUNS {
        archive.retain(trials(run_id, count));
    }
    archive
}

/// The file of a project that ran `archive`. The records of its runs say no
/// more than their numbers: a run that does not read keeps the decks it ran.
fn saved(archive: &ExecutedDeckArchive) -> String {
    let results: ProjectSimulationResults = ProjectSimulationResultsData {
        runs: serde_json::from_value(json!([{"id": 1}, {"id": 2}])).expect("two records"),
        next_run_id: 2,
        executed_decks: ProjectExecutedDecks::from_archive(archive, RUNS.into_iter()),
        ..Default::default()
    }
    .into();
    serde_json::to_string(&results).expect("the results are written")
}

fn opened(file: &str) -> Result<RestoredProjectSimulationResults<AnalysisResult>, String> {
    let mut results: ProjectSimulationResults =
        serde_json::from_str(file).map_err(|error| error.to_string())?;
    results.leave_out_refused_runs(|_, _| Ok(()));
    results.restore_with(|analysis| analysis.into_analysis())
}

/// A session keeps two Monte Carlo runs of a thousand trials in well under a
/// megabyte. The file holds them as the session does, so it stays that small,
/// and both runs open again with the text each trial solved.
#[test]
fn two_runs_of_a_thousand_trials_open_again_with_every_deck() {
    let kept = kept(1000);
    let file = saved(&kept);
    let opened = opened(&file)
        .unwrap_or_else(|error| panic!("{} bytes of file: {error}", file.len()))
        .executed_decks;
    for run_id in RUNS {
        let (kept, opened) = (kept.get(run_id).unwrap(), opened.get(run_id).unwrap());
        assert_eq!(kept, opened, "every trial reads as it was solved");
        assert_eq!(kept.bytes(), opened.bytes());
        for (kept, opened) in kept.points.iter().zip(&opened.points) {
            assert_eq!(kept.deck.digest(), opened.deck.digest());
        }
    }
    assert!(file.len() < 1_000_000, "{} bytes of file", file.len());
}

/// A file whose deck changes its text where the text has nothing to change
/// opens without the decks of that run, and with those of the other.
#[test]
fn a_run_whose_deck_does_not_fit_its_text_opens_without_its_decks() {
    let file: Value = serde_json::from_str(&saved(&kept(3))).expect("the file reads");
    let text = file["executed_decks"]["texts"][1].as_str().expect("a text");
    let (end, letter) = (text.len(), text.find('\u{b5}').expect("a wide character"));
    let change = |from: usize, to: usize| json!({"from": from, "to": to, "text": "x"});
    for (damage, changes) in [
        ("past the end", json!([change(end, end + 1)])),
        ("backwards", json!([change(9, 8)])),
        ("through a character", json!([change(0, letter + 1)])),
        ("out of order", json!([change(20, 25), change(0, 5)])),
        ("over another", json!([change(0, 5), change(4, 9)])),
        ("twice at one place", json!([change(5, 5), change(5, 5)])),
    ] {
        let mut file = file.clone();
        file["executed_decks"]["decks"][1]["points"][2]["changes"] = changes;
        let opened = opened(&file.to_string())
            .unwrap_or_else(|error| panic!("{damage}: {error}"))
            .executed_decks;
        assert!(
            opened.get(1).is_some(),
            "{damage}: the sound run keeps its decks"
        );
        assert!(
            opened.get(2).is_none(),
            "{damage}: the damaged run has none"
        );
        let decks: ProjectExecutedDecks =
            serde_json::from_value(file["executed_decks"].clone()).expect("the shape reads");
        assert!(decks.into_archive().is_err(), "{damage}");
    }
}

/// What the last run of each deck read is in the file while the file holds
/// the run, each text once, and opens again. One that names a text the file
/// lacks is left out, and the decks the runs executed open as they were.
#[test]
fn what_a_decks_last_run_read_opens_again_with_the_run() {
    let mut archive = kept(3);
    let text = archive.get(2).unwrap().points[0].deck.shared().clone();
    let reading = |run_id: u64| DeckReading {
        deck: uuid::Uuid::new_v4(),
        run_id,
        text: text.clone(),
        includes: vec![("C:/k/load.inc".to_owned(), "R1 a 0 1k\n".into())],
    };
    let (kept, gone) = (reading(2), reading(9));
    archive.keep_reading(kept.clone());
    archive.keep_reading(gone);

    let file = saved(&archive);
    let read = opened(&file).expect("the file opens").executed_decks;
    assert_eq!(read.readings(), [kept]);

    let mut file: Value = serde_json::from_str(&file).expect("the file reads");
    let decks = &mut file["executed_decks"];
    let texts = decks["texts"].as_array().expect("texts").len();
    assert_eq!(texts, 3, "the runs' two texts and the included file's");
    decks["readings"][0]["includes"][0]["text"] = json!(texts);
    let read = opened(&file.to_string())
        .expect("the damaged file opens")
        .executed_decks;
    assert!(read.readings().is_empty());
    assert!(RUNS.iter().all(|run| read.get(*run).is_some()));
}
