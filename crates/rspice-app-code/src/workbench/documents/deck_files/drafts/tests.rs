//! Drafts of decks' unsaved work, kept and offered back: each edit on its
//! own, whatever became of the other files since.

use super::super::tests::{Folder, look, opened, root};
use super::*;
use crate::workbench::code::tests::SourceHarness;
use crate::workbench::documents::netlist_document::edit_deck_file;
use rspice_app_services::workbench::lifecycle::project_checkpoint::keep_unsaved_checkpoints_in;

const PERIOD: Duration = Duration::from_secs(60);
const DECK: &str = "* drafted\n.include a.inc\n.include b.inc\nV1 in 0 1\n.op\n.end\n";
const MINE: &str = "* drafted, mine\n.include a.inc\n.include b.inc\nV1 in 0 1\n.op\n.end\n";

/// Let `after` pass and keep the drafts then due: why any was not kept.
fn tick(harness: &mut SourceHarness, started: Instant, after: Duration) -> Vec<String> {
    let messages = harness.wb.messages();
    harness.state.deck_drafts.tick(
        &harness.model,
        &harness.state.netlist,
        PERIOD,
        started + after,
        &egui::Context::default(),
        messages,
    )
}

/// Keep the drafts of what the open decks hold, then lose the session.
fn lose_session(mut harness: SourceHarness) {
    let started = Instant::now();
    for after in [Duration::ZERO, PERIOD] {
        assert_eq!(tick(&mut harness, started, after), Vec::<String>::new());
    }
}

/// Open the include `path` beside the deck and give it `text`.
fn edit_include(harness: &mut SourceHarness, path: &Path, text: &str) {
    let messages = harness.wb.messages();
    let netlist = &mut harness.state.netlist;
    let id = netlist.decks.first().expect("a deck is open").id;
    show_include(
        &mut harness.model,
        netlist,
        &mut harness.state.netlist_open_documents,
        id,
        path,
        messages,
    )
    .expect("the include opens");
    assert!(edit_deck_file(&mut harness.model, netlist, text.to_owned()));
}

fn restore(harness: &mut SourceHarness) -> Result<(), String> {
    let messages = harness.wb.messages();
    harness.state.deck_drafts.answer(
        Some(true),
        &mut harness.model,
        &mut harness.state.netlist,
        &mut harness.state.netlist_open_documents,
        &mut harness.runs,
        messages,
    )
}

fn offered(harness: &SourceHarness) -> Vec<String> {
    harness
        .state
        .deck_drafts
        .offered_paths()
        .map(file_name)
        .collect()
}

/// One include is gone and another cannot be read: the deck's edits come
/// back, so does the text of the include that is gone, and the third edit
/// is named and offered again at the next open, alone.
#[test]
fn each_edit_of_a_draft_is_put_back_on_its_own() {
    let folder = Folder::new("draft-each");
    let _kept = keep_unsaved_checkpoints_in(folder.0.join("recovery"));
    let path = folder.write("main.cir", DECK.as_bytes());
    let gone = folder.write("a.inc", b"R1 in 0 1k\r\n");
    let locked = folder.write("b.inc", b"R2 in 0 1k\n");
    let mut harness = opened(&path);
    assert!(edit_deck_file(
        &mut harness.model,
        &mut harness.state.netlist,
        MINE.to_owned()
    ));
    edit_include(&mut harness, &gone, "R1 in 0 2k\n");
    edit_include(&mut harness, &locked, "R2 in 0 2k\n");
    lose_session(harness);
    std::fs::remove_file(&gone).expect("the include is deleted");
    std::fs::remove_file(&locked).expect("the include is replaced");
    // A folder in its place is there and does not read.
    std::fs::create_dir(&locked).expect("the include is replaced");

    let mut harness = opened(&path);
    let started = Instant::now();
    assert_eq!(
        tick(&mut harness, started, Duration::ZERO),
        Vec::<String>::new()
    );
    assert_eq!(offered(&harness), ["main.cir", "a.inc", "b.inc"]);
    let refusal = restore(&mut harness).expect_err("b.inc is named");
    assert!(refusal.contains("b.inc"), "{refusal}");
    assert!(!refusal.contains("a.inc"), "{refusal}");
    assert!(root(&harness).dirty);
    assert_eq!(root(&harness).text, MINE);
    let messages = harness.wb.messages();
    let deck = harness.state.netlist.decks.first_snapshot().expect("open");
    let [include] = &deck.includes[..] else {
        panic!("one include is open: {:?}", deck.includes);
    };
    assert!(include.dirty && include.deleted);
    assert_eq!(include.text, "R1 in 0 2k\n");
    let file = harness
        .state
        .netlist
        .decks
        .include_mut(deck.id, &include.key())
        .expect("the include is open");
    save_file(file, messages).expect("Save writes the file again");
    assert_eq!(
        std::fs::read(&gone).expect("the include"),
        b"R1 in 0 2k\r\n"
    );
    drop(harness);

    std::fs::remove_dir(&locked).expect("the include is back");
    std::fs::write(&locked, "R2 in 0 1k\n").expect("the include is back");
    let mut offers = Vec::new();
    // The deck's own edits were not saved, so both drafts are there.
    let mut harness = opened(&path);
    let _ = tick(&mut harness, started, Duration::ZERO);
    let mut held = Vec::new();
    while harness.state.deck_drafts.offering() {
        offers.push(offered(&harness));
        // The offer's lock is held, so the next open is offered the other.
        held.push(harness);
        harness = opened(&path);
        let _ = tick(&mut harness, started, Duration::ZERO);
    }
    assert!(offers.contains(&vec!["b.inc".to_owned()]), "{offers:?}");
}

/// A deck whose tab holds the text of a file deleted on disk has work not on
/// disk as the close question counts it, edited or not: it is drafted, and
/// offered back on the page that says the file is missing.
#[test]
fn a_deck_deleted_on_disk_is_drafted_and_comes_back_on_its_missing_page() {
    let folder = Folder::new("draft-deleted");
    let _kept = keep_unsaved_checkpoints_in(folder.0.join("recovery"));
    let path = folder.write("main.cir", DECK.as_bytes());
    let mut harness = opened(&path);
    std::fs::remove_file(&path).expect("the deck is deleted");
    assert_eq!(look(&mut harness).len(), 1);
    assert!(root(&harness).deleted && !root(&harness).dirty);
    let decks = harness.model.workspace.content.decks.clone();
    lose_session(harness);

    let mut harness = crate::workbench::code::tests::harness();
    harness.model.workspace.content.decks = decks;
    let messages = harness.wb.messages();
    open_project_deck(
        &mut harness.model,
        &mut harness.state.netlist,
        &mut harness.state.netlist_open_documents,
        &mut harness.runs,
        messages,
    );
    assert!(missing_deck_in_front(&harness.model, &harness.state.netlist).is_some());
    assert_eq!(
        tick(&mut harness, Instant::now(), Duration::ZERO),
        Vec::<String>::new()
    );
    assert_eq!(offered(&harness), ["main.cir"]);
    restore(&mut harness).expect("the deck comes back");
    assert!(missing_deck_in_front(&harness.model, &harness.state.netlist).is_none());
    assert!(root(&harness).deleted);
    assert_eq!(root(&harness).text, DECK);
    assert_eq!(harness.model.simulation.source.netlist_content, DECK);

    // With the file back as it was there is nothing to put back.
    lose_session(harness);
    std::fs::write(&path, DECK).expect("the deck is back");
    let mut harness = opened(&path);
    let _ = tick(&mut harness, Instant::now(), Duration::ZERO);
    assert!(!harness.state.deck_drafts.offering());
}

/// A deck whose draft cannot be kept says so once, and the decks after it
/// keep theirs.
#[test]
fn a_draft_that_cannot_be_kept_is_told_once_and_stops_no_other() {
    let folder = Folder::new("draft-refused");
    let recovery = folder.0.join("recovery");
    let _kept = keep_unsaved_checkpoints_in(recovery.clone());
    let first = folder.write("first.cir", DECK.as_bytes());
    let second = folder.write("second.cir", DECK.as_bytes());
    let mut harness = opened(&first);
    assert!(edit_deck_file(
        &mut harness.model,
        &mut harness.state.netlist,
        MINE.to_owned()
    ));
    let messages = harness.wb.messages();
    open_deck(
        &mut harness.model,
        &mut harness.state.netlist,
        &mut harness.state.netlist_open_documents,
        &mut harness.runs,
        &second,
        messages,
    )
    .expect("the second deck opens");
    assert!(edit_deck_file(
        &mut harness.model,
        &mut harness.state.netlist,
        MINE.to_owned()
    ));
    // A file stands where the first deck's drafts would go.
    let blocked = super::folder(&first).expect("a place for drafts");
    std::fs::create_dir_all(blocked.parent().expect("the drafts' folder")).expect("the folder");
    std::fs::write(&blocked, "").expect("the file in the way");

    let started = Instant::now();
    assert_eq!(
        tick(&mut harness, started, Duration::ZERO),
        Vec::<String>::new()
    );
    let told = tick(&mut harness, started, PERIOD);
    assert_eq!(told.len(), 1, "{told:?}");
    assert_eq!(
        tick(&mut harness, started, PERIOD * 2),
        Vec::<String>::new(),
        "it is said once"
    );
    drop(harness);
    let mut harness = opened(&second);
    let _ = tick(&mut harness, started, Duration::ZERO);
    assert_eq!(offered(&harness), ["second.cir"]);
}

/// Windows reads a path whatever its case, and so does the search for a
/// draft.
#[cfg(windows)]
#[test]
fn a_draft_is_offered_to_the_deck_opened_by_its_path_in_another_case() {
    let folder = Folder::new("draft-case");
    let _kept = keep_unsaved_checkpoints_in(folder.0.join("recovery"));
    let path = folder.write("Amp.cir", DECK.as_bytes());
    let mut harness = opened(&path);
    assert!(edit_deck_file(
        &mut harness.model,
        &mut harness.state.netlist,
        MINE.to_owned()
    ));
    lose_session(harness);
    let mut harness = opened(&folder.0.join("amp.CIR"));
    let _ = tick(&mut harness, Instant::now(), Duration::ZERO);
    assert_eq!(offered(&harness), ["Amp.cir"]);
    restore(&mut harness).expect("the edits come back");
    assert_eq!(root(&harness).text, MINE);
}
