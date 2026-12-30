//! A deck's files read again from disk on machines of every size: a file
//! changed on disk is weighed as an open weighs it, by the memory a test
//! says its machine has, never by the memory it has.

use std::path::{Path, PathBuf};

use rspice_simulation::execution::preparation::MachineMemory;

use super::*;
use crate::workbench::code::tests::{SourceHarness, harness};
use crate::workbench::documents::deck_memory::assume_machine_memory_here;
use crate::workbench::documents::netlist_document::edit_deck_file;

const MB: u64 = 1024 * 1024;
const GB: u64 = 1024 * MB;

const DECK: &str = "* weighed\nV1 in 0 1\nR1 in 0 1k\n.op\n.end\n";

#[test]
fn an_include_check_matches_the_open_tab_with_native_path_rules() {
    let same = |a: &str, b: &str| same_file_path(Path::new(a), Path::new(b));
    assert_eq!(same("models/r.inc", r"models\r.inc"), cfg!(windows));
    assert_eq!(same("models/r.inc", "Models/R.INC"), cfg!(windows));
    assert!(!same("models/r.inc", "models/x.inc"));
    if cfg!(windows) {
        assert!(same("C:/project/models/r.inc", r"C:/project\models/r.inc"));
        assert!(same(
            "C:/project/models/r.inc",
            r"\\?\C:\PROJECT\models\r.inc"
        ));
        assert!(same("//host/models/r.inc", r"\\?\UNC\host\models\r.inc"));
        assert!(!same("host/models/r.inc", r"\\?\UNC\host\models\r.inc"));
    }
}

/// A folder of its own for one test's deck files, gone when it ends.
pub(super) struct Folder(pub(super) PathBuf);

impl Folder {
    pub(super) fn new(label: &str) -> Self {
        let path = crate::fixture_root::canonical_temp_dir()
            .join(format!("rspice-deck-files-{label}-{}", std::process::id()));
        std::fs::create_dir_all(&path).expect("the folder");
        Self(path)
    }

    pub(super) fn write(&self, name: &str, bytes: &[u8]) -> PathBuf {
        let path = self.0.join(name);
        std::fs::write(&path, bytes).expect("the deck file");
        path
    }
}

impl Drop for Folder {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

/// From now on, this test's machine has `installed` bytes, `free` of them
/// free.
fn machine(installed: u64, free: u64) {
    assume_machine_memory_here(Some(MachineMemory {
        installed_bytes: installed,
        free_bytes: free,
    }));
}

/// The deck at `path`, open.
pub(super) fn opened(path: &Path) -> SourceHarness {
    let mut harness = harness();
    let messages = harness.wb.messages();
    open_deck(
        &mut harness.model,
        &mut harness.state.netlist,
        &mut harness.state.netlist_open_documents,
        &mut harness.runs,
        path,
        messages,
    )
    .expect("the deck opens");
    harness
}

/// Look at the disk, as the page does when it is shown.
pub(super) fn look(harness: &mut SourceHarness) -> Vec<String> {
    let messages = harness.wb.messages();
    check_disk(
        &mut harness.model,
        &mut harness.state.netlist,
        &mut harness.state.disk_looks,
        messages,
    )
}

pub(super) fn root(harness: &SourceHarness) -> &OpenFile {
    &harness
        .state
        .netlist
        .decks
        .first()
        .expect("a deck is open")
        .root
}

#[test]
fn a_deck_keeps_its_edit_after_a_hard_link_collision_and_a_case_change() {
    let folder = Folder::new("rename");
    let path = folder.write("b.cir", DECK.as_bytes());
    let link = folder.0.join("other.cir");
    std::fs::hard_link(&path, &link).expect("a second entry for the deck");
    let mut harness = opened(&path);
    let messages = harness.wb.messages();
    let id = harness.state.netlist.decks.first().expect("open").id;
    let edited = format!("{DECK}* mine\n");
    let netlist = &mut harness.state.netlist;
    assert!(edit_deck_file(&mut harness.model, netlist, edited.clone()));
    assert_eq!(
        rename_deck(&mut harness.model, netlist, id, "other.cir", messages),
        Err("A file named other.cir is already in that folder.".to_owned())
    );
    assert!(netlist.decks.unsaved(id).is_some());
    rename_deck(&mut harness.model, netlist, id, "B.cir", messages).expect("change the case");
    save_shown_file(netlist, messages).expect("save under the new name");
    assert!(root(&harness).path.ends_with("B.cir"));
    assert_eq!(
        std::fs::read_to_string(folder.0.join("B.cir")).unwrap(),
        edited
    );
    assert_eq!(std::fs::read_to_string(link).unwrap(), DECK);
}

/// A deck is not renamed while its save is written: the save would make the
/// old file again and find no tab to land on. Once it has ended the deck
/// takes the new name, and is saved under it.
#[test]
fn a_deck_is_renamed_only_once_its_save_has_ended() {
    let folder = Folder::new("rename-saving");
    let path = folder.write("a.cir", DECK.as_bytes());
    let mut harness = opened(&path);
    let messages = harness.wb.messages();
    let id = harness.state.netlist.decks.first().expect("open").id;
    let edited = format!("{DECK}* mine\n");
    assert!(edit_deck_file(
        &mut harness.model,
        &mut harness.state.netlist,
        edited.clone()
    ));
    read_decks_away_here();
    let held = hold_next_file_task();
    harness
        .state
        .start_file_save(SaveScope::Front, None, messages)
        .expect("the save starts");
    let rename = |harness: &mut SourceHarness| {
        rename_deck(
            &mut harness.model,
            &mut harness.state.netlist,
            id,
            "b.cir",
            messages,
        )
    };
    assert_eq!(
        rename(&mut harness),
        Err("a.cir is still being saved.".to_owned())
    );
    drop(held);
    let saved = loop {
        if let Some(saved) = harness.state.poll_file_save() {
            break saved;
        }
        std::thread::sleep(std::time::Duration::from_millis(1));
    };
    saved.expect("the deck is saved");
    rename(&mut harness).expect("the deck is renamed");
    assert!(!path.exists());
    assert!(root(&harness).pending_save.is_none());
    assert_eq!(
        std::fs::read_to_string(folder.0.join("b.cir")).expect("the renamed deck"),
        edited
    );
}

/// A file grown on disk past what the machine can hold is not read again,
/// as an open would not read it: the look says why, in the open's words,
/// the tab keeps its text, and Save does not write over the file it could
/// not read.
#[test]
fn a_file_grown_on_disk_past_the_machines_memory_is_not_read_again() {
    let folder = Folder::new("grown");
    let path = folder.write("grown.cir", DECK.as_bytes());
    machine(64 * GB, 32 * GB);
    let mut harness = opened(&path);
    let messages = harness.wb.messages();

    let mut grown = DECK.as_bytes().to_vec();
    grown.resize(10 * MB as usize, b'*');
    std::fs::write(&path, &grown).expect("another writer");
    machine(16 * MB, 16 * MB);
    let refusal = "grown.cir is 10 MB. Opening it needs about 22 MB of memory, more than \
                   the 16 MB this computer has. Open it on a computer with more memory.";

    assert_eq!(look(&mut harness), vec![refusal.to_owned()]);
    assert_eq!(root(&harness).text, DECK);
    assert!(!root(&harness).dirty);
    assert!(root(&harness).disk_change.is_none());

    let file = &mut harness
        .state
        .netlist
        .decks
        .first_mut()
        .expect("a deck is open")
        .root;
    assert_eq!(save_file(file, messages), Err(refusal.to_owned()));
    assert_eq!(
        std::fs::metadata(&path).expect("the file").len(),
        10 * MB,
        "the file on disk is as the other writer left it"
    );
}

/// A file read again from disk weighs the deck as an open weighs it: its
/// language features go off when its indexes need more memory than is
/// free, and come back once they fit, whether the tab held no edits or the
/// reader chose Reload over theirs.
#[test]
fn a_file_read_again_from_disk_weighs_the_deck_as_an_open_does() {
    let folder = Folder::new("weighed");
    let path = folder.write("weighed.cir", DECK.as_bytes());
    machine(64 * GB, 32 * GB);
    let mut harness = opened(&path);
    let messages = harness.wb.messages();
    let id = harness.state.netlist.decks.first().expect("open").id;
    assert_eq!(harness.state.netlist.language_off(), None);

    let longer = format!("{DECK}* written again\n");
    std::fs::write(&path, &longer).expect("another writer");
    machine(64 * GB, 100);
    assert_eq!(
        look(&mut harness),
        vec!["Reloaded weighed.cir: changed on disk.".to_owned()]
    );
    assert_eq!(root(&harness).text, longer.as_str());
    assert_eq!(
        harness
            .state
            .netlist
            .language_off()
            .map(|off| (off.deck, off.deck_bytes, off.free)),
        Some((id, longer.len() as u64, 100))
    );

    assert!(edit_deck_file(
        &mut harness.model,
        &mut harness.state.netlist,
        format!("{longer}* mine\n")
    ));
    let again = format!("{DECK}* written again, and again\n");
    std::fs::write(&path, &again).expect("another writer");
    machine(64 * GB, 32 * GB);
    assert_eq!(look(&mut harness), Vec::<String>::new());
    assert!(root(&harness).disk_change.is_some(), "the tab holds edits");
    assert!(harness.state.netlist.language_off().is_some());

    reload_from_disk(
        &mut harness.model,
        &mut harness.state.netlist,
        None,
        messages,
    )
    .expect("the file reloads");
    assert_eq!(root(&harness).text, again.as_str());
    assert_eq!(harness.state.netlist.language_off(), None);
}

/// A file whose bytes on disk no longer read as text is not saved over: the
/// save says why it could not check the file, and a look at the disk passes
/// it over without a notice, as another program may hold a file a moment.
#[test]
fn a_file_that_cannot_be_read_back_says_why() {
    let folder = Folder::new("unreadable");
    let path = folder.write("unread.cir", DECK.as_bytes());
    let mut harness = opened(&path);
    let messages = harness.wb.messages();
    assert!(edit_deck_file(
        &mut harness.model,
        &mut harness.state.netlist,
        format!("{DECK}* mine\n")
    ));
    // UTF-8's byte-order mark, then bytes that are not UTF-8.
    let unreadable = b"\xef\xbb\xbf* \xff\xfe\n";
    std::fs::write(&path, unreadable).expect("another writer");

    assert_eq!(look(&mut harness), Vec::<String>::new());
    assert!(!root(&harness).deleted);
    assert!(root(&harness).disk_change.is_none());

    let file = &mut harness
        .state
        .netlist
        .decks
        .first_mut()
        .expect("a deck is open")
        .root;
    assert_eq!(
        save_file(file, messages),
        Err(
            "unread.cir was not saved, because it could not be read to check that nothing else \
             changed it: the file could not be read as text: invalid utf-8 sequence of 1 bytes \
             from index 2"
                .to_owned()
        )
    );
    assert_eq!(std::fs::read(&path).expect("the file"), unreadable);
    assert!(root(&harness).dirty);
}

/// The project reads a copy of an open deck from now on. What is typed is
/// saved in the copy, and the file that was copied stays as it is.
#[test]
fn an_open_deck_goes_by_the_copy_that_the_project_reads() {
    let folder = Folder::new("copied");
    let original = folder.write("original.cir", DECK.as_bytes());
    let in_copy = format!("{DECK}* of the copy\n");
    let copy = folder.write("copy.cir", in_copy.as_bytes());
    let mut harness = opened(&original);
    let messages = harness.wb.messages();
    let id = harness.state.netlist.decks.first().expect("open").id;
    relocate(&mut harness.model, id, &copy);
    follow_files(
        &mut harness.model,
        &mut harness.state.netlist,
        &mut harness.state.disk_looks,
        messages,
    );
    assert_eq!(root(&harness).path, copy);
    assert_eq!(root(&harness).text, in_copy.as_str());

    let edited = format!("{in_copy}* mine\n");
    let netlist = &mut harness.state.netlist;
    assert!(edit_deck_file(&mut harness.model, netlist, edited.clone()));
    save_shown_file(netlist, messages).expect("it is saved");
    assert_eq!(std::fs::read_to_string(copy).unwrap(), edited);
    assert_eq!(std::fs::read_to_string(original).unwrap(), DECK);
}
