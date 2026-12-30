//! A deck's language features read the files its include lines read that no
//! tab holds, as the check of the deck read them: a library's lines outside
//! every section and those of the sections the deck selects. The files are
//! weighed with the deck, unless the reader chose to index it anyway.

use rspice_simulation::execution::preparation::MachineMemory;

use super::*;
use crate::workbench::code::tests::{SourceHarness, harness};
use crate::workbench::documents::deck_files::{DeckFiles, OpenDeck, show_deck};
use crate::workbench::documents::deck_memory::assume_machine_memory_here;

/// A library of two corners, each defining its own transistor model.
const LIBRARY: &str = "* corners\n.lib tt\n.model nch nmos level=1 vto=0.4\n.endl tt\n.lib ff\n.model nfast nmos level=1 vto=0.3\n.endl ff\n";

/// A deck that reads the library's `tt` corner.
const DECK: &str = "bench\n.lib corners.lib tt\nM1 d g 0 0 nch\nV1 d 0 1\nV2 g 0 1\n.op\n.end\n";

/// A folder of its own for one test's files, gone when it ends.
struct Folder(PathBuf);

impl Folder {
    fn new(label: &str) -> Self {
        let path = crate::fixture_root::canonical_temp_dir().join(format!(
            "rspice-read-include-{label}-{}",
            uuid::Uuid::new_v4()
        ));
        std::fs::create_dir_all(&path).expect("the folder");
        Self(path)
    }

    fn write(&self, name: &str, text: &str) -> PathBuf {
        let path = self.0.join(name);
        std::fs::write(&path, text).expect("the file");
        path
    }
}

impl Drop for Folder {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

/// The deck at `path`, of `text`, open and in front, checked once.
fn opened(path: &Path, text: &str) -> SourceHarness {
    let mut harness = harness();
    harness
        .state
        .netlist
        .decks
        .put(OpenDeck::in_memory(path, text));
    let deck_id = harness
        .state
        .netlist
        .decks
        .first()
        .expect("a deck is open")
        .id;
    assert!(show_deck(
        &mut harness.model,
        &mut harness.state.netlist,
        deck_id
    ));
    check(&mut harness);
    harness
}

/// Check the text in front, as the editor does once the writer pauses.
fn check(harness: &mut SourceHarness) {
    let revision = harness.state.netlist.revision;
    validate_visible_source_in(
        &harness.model,
        &mut harness.state.netlist,
        &harness.state.source_editing.include_resolutions,
        revision,
        MessageCatalog::new(crate::workbench::UiTextLocale::EnglishUnitedStates),
    );
}

#[test]
fn an_older_check_cannot_put_a_dropped_include_back() {
    let folder = Folder::new("stale");
    folder.write("corners.lib", LIBRARY);
    let path = folder.write("top.cir", DECK);
    let mut harness = opened(&path, DECK);
    let check_now = |harness: &SourceHarness| {
        let netlist = &harness.state.netlist;
        SourceCheck::of(
            &harness.model,
            netlist,
            &harness.state.source_editing.include_resolutions,
            netlist.revision,
            MessageCatalog::new(crate::workbench::UiTextLocale::EnglishUnitedStates),
        )
        .run(&rspice_core::NoAbort)
    };
    let old = check_now(&harness);
    assert_eq!(old.read_includes.as_ref().unwrap().1.len(), 1);
    assert!(super::super::edit_deck_file(
        &mut harness.model,
        &mut harness.state.netlist,
        DECK.replace(".lib corners.lib tt", ".model nch nmos level=1 vto=0.4")
    ));
    let current = check_now(&harness);
    let basis = current.basis.clone();
    for results in [[old.clone(), current.clone()], [current, old]] {
        let mut netlist = harness.state.netlist.clone();
        for result in results {
            receive_check(&mut netlist, &basis, result);
        }
        assert_eq!(netlist.diag_revision, Some(netlist.revision));
        assert!(netlist.decks.first().unwrap().read_includes.is_empty());
    }
}

fn deck(harness: &SourceHarness) -> DeckFiles {
    harness
        .state
        .netlist
        .decks
        .first_snapshot()
        .expect("a deck is open")
}

/// Put the caret on the start of `word` in the shown text, after `after`.
fn caret_on(harness: &mut SourceHarness, after: &str, word: &str) {
    let text = &harness.model.simulation.source.netlist_content;
    let from = text.find(after).expect("the text holds the anchor");
    let byte = from
        + text[from..]
            .find(word)
            .expect("the word follows the anchor");
    harness.state.netlist.cursor_char_index = text[..byte].chars().count();
}

fn go_to_definition(harness: &mut SourceHarness) -> Result<String, String> {
    super::super::language::go_to_definition_at_cursor_in(
        &mut harness.model,
        &mut harness.state.netlist,
        &mut harness.state.netlist_open_documents,
        &mut harness.wb,
    )
}

/// Go to definition from a use opens the definition every reader binds.
/// Where the instances of a subcircuit bind several it lists the name's
/// definitions.
#[test]
fn go_to_definition_follows_the_branches_the_instances_take() {
    let folder = Folder::new("branches");
    let go = |modes: [u32; 2], before: &str, needle: &str| {
        let [one, two] = modes;
        let text = format!(
            "branches\nX1 a 0 cell MODE={one}\nX2 b 0 cell MODE={two}\n\
             .subckt cell p n MODE=1\n.if (MODE==1)\n.param rv=1k\n{before}.else\n\
             .param rv=2k\nR2 p n {{rv}}\n.endif\nR1 p n {{rv}}\n.ends\n.end\n"
        );
        let mut harness = opened(&folder.write("top.cir", &text), &text);
        caret_on(&mut harness, needle, "rv");
        let said = go_to_definition(&mut harness).expect("the name has a definition");
        (harness.state.netlist.requested_line, said)
    };
    let listed = "Found 2 definitions of rv; the navigator lists where each one is.";
    assert_eq!(go([1, 2], "", "R1 p n"), (None, listed.to_owned()));
    let opened = |line| (Some(line), "Opened definition of rv".to_owned());
    assert_eq!(go([1, 1], "", "R1 p n"), opened(6));
    assert_eq!(go([2, 2], "", "R1 p n"), opened(8));
    // Only the instances that take a branch read what is in it.
    assert_eq!(go([1, 2], "R3 p n {rv}\n", "R3 p n"), opened(6));
    assert_eq!(go([1, 2], "", "R2 p n"), opened(8));
}

/// Go to definition and Find references reach a model the deck's `.lib`
/// line reads from a library no tab holds, and nothing of the section it
/// does not select.
#[test]
fn go_to_definition_and_find_references_reach_the_section_of_a_library_no_tab_holds() {
    let folder = Folder::new("reach");
    folder.write("corners.lib", LIBRARY);
    let path = folder.write("top.cir", DECK);
    let mut harness = opened(&path, DECK);

    let read = &deck(&harness).read_includes;
    assert!(
        deck(&harness).includes.is_empty(),
        "no tab holds the library"
    );
    assert_eq!(
        read.iter()
            .map(|read| (read.name(), read.text.as_str().to_owned()))
            .collect::<Vec<_>>(),
        [(
            "corners.lib".to_owned(),
            "* corners\n\n.model nch nmos level=1 vto=0.4\n\n\n\n\n".to_owned()
        )],
        "the deck reads the lines outside every section and the tt corner's"
    );

    caret_on(&mut harness, "M1", "nch");
    let said = super::super::references::find_references(
        &harness.model,
        &mut harness.state.netlist,
        &mut harness.wb,
    )
    .expect("the model has places");
    let rows = harness
        .wb
        .source_references
        .as_ref()
        .expect("the References page holds a list")
        .rows
        .iter()
        .map(|row| (row.logical_path.clone(), row.line, row.text.clone()))
        .collect::<Vec<_>>();
    assert_eq!(
        rows,
        [
            ("top.cir".to_owned(), 3, "M1 d g 0 0 nch".to_owned()),
            (
                "corners.lib".to_owned(),
                3,
                ".model nch nmos level=1 vto=0.4".to_owned()
            ),
        ],
        "{said}"
    );

    assert_eq!(go_to_definition(&mut harness).map(|_| ()), Ok(()));
    let front = harness.state.netlist.front.include().map(str::to_owned);
    assert_eq!(
        front.as_deref().map(Path::new).and_then(Path::file_name),
        Some(std::ffi::OsStr::new("corners.lib")),
        "the library opens"
    );
    assert_eq!(harness.state.netlist.requested_line, Some(3));
}

/// A model only the corner the deck does not select defines is defined
/// nowhere the deck reads.
#[test]
fn a_model_of_a_corner_the_deck_does_not_select_is_not_reached() {
    let folder = Folder::new("unselected");
    folder.write("corners.lib", LIBRARY);
    let text = DECK.replace("M1 d g 0 0 nch\n", "M1 d g 0 0 nch\nM2 d g 0 0 nfast\n");
    let path = folder.write("top.cir", &text);
    let mut harness = opened(&path, &text);

    caret_on(&mut harness, "M2", "nfast");
    assert!(go_to_definition(&mut harness).is_err());
    assert_eq!(harness.state.netlist.front.include(), None);
}

/// The files a deck's include lines read are weighed with it: once the
/// check reads a library too big for the memory free, the deck's language
/// features go off. Indexed anyway, the deck is not weighed again when the
/// library changes.
#[test]
fn the_files_a_deck_reads_are_weighed_with_it_unless_it_was_indexed_anyway() {
    let folder = Folder::new("weighed");
    let padding = "* the corners as measured\n".repeat(400);
    let library = folder.write("corners.lib", &format!("{padding}{LIBRARY}"));
    let path = folder.write("top.cir", DECK);
    // Room for the deck's own indexes, not for the library's.
    let free = 4 * DECK.len() as u64 + 1000;
    assume_machine_memory_here(Some(MachineMemory {
        installed_bytes: 64 << 30,
        free_bytes: free,
    }));
    let mut harness = opened(&path, DECK);

    let read = deck(&harness).read_includes[0].text.len() as u64;
    let id = deck(&harness).id;
    assert_eq!(
        harness
            .state
            .netlist
            .language_off()
            .map(|off| (off.deck, off.deck_bytes, off.free)),
        Some((id, DECK.len() as u64 + read, free))
    );

    harness.state.netlist.index_anyway();
    std::fs::write(&library, format!("{padding}{padding}{LIBRARY}")).expect("another writer");
    check(&mut harness);
    assert!(
        deck(&harness).read_includes[0].text.len() as u64 > read,
        "the check read the library again"
    );
    assert_eq!(harness.state.netlist.language_off(), None);
}

/// A deck whose two includes each define a subcircuit `amp`, neither open.
const TWO_AMPS: &str =
    "two amps\n.include a.inc\n.include b.inc\n* which amp\nX1 in out amp\n.op\n.end\n";

/// Each file's name, then its rows as label, meta and line.
type Searched = Vec<(String, Vec<(String, String, usize)>)>;

/// What the outline's search lists for `query`.
fn searched(harness: &mut SourceHarness, query: &str, line: Option<usize>) -> Searched {
    let index =
        super::super::language::project_index_now(&harness.model, &mut harness.state.netlist)
            .expect("the deck is indexed");
    index
        .search(
            query,
            line,
            MessageCatalog::new(crate::workbench::UiTextLocale::EnglishUnitedStates),
        )
        .into_iter()
        .map(|file| {
            (
                file.name,
                file.hits
                    .into_iter()
                    .map(|hit| (hit.label, hit.meta, hit.location.line))
                    .collect(),
            )
        })
        .collect()
}

/// A name two files define is found in both: the outline's search lists
/// each file's, Go to definition from a place that binds neither opens that
/// list, and Find references reads the files no tab holds.
#[test]
fn a_name_two_files_define_is_found_in_both() {
    let folder = Folder::new("two-amps");
    folder.write("a.inc", ".subckt amp in out\nR1 in out 1k\n.ends amp\n");
    folder.write(
        "b.inc",
        "* the fast one\n.subckt amp in out\nR1 in out 2k\n.ends amp\n",
    );
    let path = folder.write("top.cir", TWO_AMPS);
    let mut harness = opened(&path, TWO_AMPS);

    assert_eq!(
        searched(&mut harness, "amp", None),
        [
            (
                "top.cir".to_owned(),
                vec![("amp".to_owned(), "used in X1 \u{b7} line 5".to_owned(), 5)]
            ),
            (
                "a.inc".to_owned(),
                vec![("amp".to_owned(), "subcircuit \u{b7} line 1".to_owned(), 1)]
            ),
            (
                "b.inc".to_owned(),
                vec![("amp".to_owned(), "subcircuit \u{b7} line 2".to_owned(), 2)]
            ),
        ]
    );
    assert_eq!(
        searched(&mut harness, "2", Some(2)),
        [
            (
                "top.cir".to_owned(),
                vec![("Line 2".to_owned(), ".include".to_owned(), 2)]
            ),
            (
                "a.inc".to_owned(),
                vec![("Line 2".to_owned(), "R1".to_owned(), 2)]
            ),
            (
                "b.inc".to_owned(),
                vec![("Line 2".to_owned(), ".subckt".to_owned(), 2)]
            ),
        ],
        "a number is each file's line, and no name holds it"
    );

    caret_on(&mut harness, "* which", "amp");
    let said = go_to_definition(&mut harness).expect("the definitions are listed");
    assert_eq!(
        said,
        "Found 2 definitions of amp; the navigator lists where each one is."
    );
    assert_eq!(harness.wb.navigator_filter(), "amp");
    assert!(harness.wb.navigator_visible);
    assert_eq!(harness.state.netlist.front.include(), None, "nothing opens");

    caret_on(&mut harness, "X1", "amp");
    super::super::references::find_references(
        &harness.model,
        &mut harness.state.netlist,
        &mut harness.wb,
    )
    .expect("the subcircuit has places");
    let files = harness
        .wb
        .source_references
        .as_ref()
        .expect("the References page holds a list")
        .rows
        .iter()
        .map(|row| (row.logical_path.clone(), row.line))
        .collect::<Vec<_>>();
    assert!(
        files.contains(&("top.cir".to_owned(), 5)),
        "the use in the deck: {files:?}"
    );
    assert!(
        files
            .iter()
            .any(|(file, _)| file == "a.inc" || file == "b.inc"),
        "a definition in a file no tab holds: {files:?}"
    );
}

/// A library no tab holds that changes on disk has the deck checked again
/// once the disk is looked at, as the page looks when it is shown or the
/// window takes the focus back: Go to definition lands where the library
/// now defines the model.
#[test]
fn a_library_no_tab_holds_that_changes_on_disk_is_read_again() {
    let folder = Folder::new("changed");
    let library = folder.write("corners.lib", LIBRARY);
    let path = folder.write("top.cir", DECK);
    let mut harness = opened(&path, DECK);
    assert_eq!(
        searched(&mut harness, "nch", None)[1],
        (
            "corners.lib".to_owned(),
            vec![("nch".to_owned(), "model \u{b7} line 3".to_owned(), 3)]
        )
    );

    // Another program moves the model two lines down.
    std::fs::write(
        &library,
        LIBRARY.replace(".lib tt\n", ".lib tt\n* typical\n* corner\n"),
    )
    .expect("another writer");
    let messages = MessageCatalog::new(crate::workbench::UiTextLocale::EnglishUnitedStates);
    // Nothing is read again until the disk is looked at.
    bring_findings_current(
        &harness.model,
        &mut harness.state.netlist,
        &harness.state.source_editing.include_resolutions,
        messages,
    );
    assert_eq!(searched(&mut harness, "nch", None)[1].1[0].2, 3);

    crate::workbench::documents::deck_files::check_disk(
        &mut harness.model,
        &mut harness.state.netlist,
        &mut harness.state.disk_looks,
        messages,
    );
    bring_findings_current(
        &harness.model,
        &mut harness.state.netlist,
        &harness.state.source_editing.include_resolutions,
        messages,
    );
    caret_on(&mut harness, "M1", "nch");
    assert_eq!(go_to_definition(&mut harness).map(|_| ()), Ok(()));
    assert_eq!(harness.state.netlist.requested_line, Some(5));
    assert!(
        deck(&harness).includes.len() == 1,
        "Go to definition opened it"
    );
}

/// An include open in a tab is the file the check read for its line, though
/// the check names that file by its canonical path: it is indexed once, as
/// the tab holds it.
#[test]
fn an_include_open_in_a_tab_is_indexed_once() {
    let folder = Folder::new("open");
    let library = folder.write("corners.lib", LIBRARY);
    let path = folder.write("top.cir", DECK);
    let mut harness = opened(&path, DECK);
    assert_eq!(
        deck(&harness).read_includes.len(),
        1,
        "the check read the library"
    );
    let deck_id = harness
        .state
        .netlist
        .decks
        .first()
        .expect("a deck is open")
        .id;
    crate::workbench::documents::deck_files::show_include(
        &mut harness.model,
        &mut harness.state.netlist,
        &mut harness.state.netlist_open_documents,
        deck_id,
        &library,
        MessageCatalog::new(crate::workbench::UiTextLocale::EnglishUnitedStates),
    )
    .expect("the library opens");
    assert_eq!(deck(&harness).includes.len(), 1, "a tab holds the library");
    assert_eq!(
        deck(&harness).unopened_includes().count(),
        0,
        "the library a tab holds is not indexed again as the check read it"
    );
}

/// The include row asks by the path the checker resolved. Its definitions
/// must point back to the editor even when the tab uses another spelling.
#[test]
fn definitions_of_an_aliased_include_point_to_its_open_tab() {
    let folder = Folder::new("alias");
    folder.write("corners.lib", LIBRARY);
    let path = folder.write("top.cir", DECK);
    let mut harness = opened(&path, DECK);
    let checked = deck(&harness).read_includes[0].key();
    let sub = folder.0.join("sub");
    std::fs::create_dir(&sub).expect("the alias folder");
    let alias = sub.join("..").join("corners.lib");
    let id = deck(&harness).id;
    crate::workbench::documents::deck_files::show_include(
        &mut harness.model,
        &mut harness.state.netlist,
        &mut harness.state.netlist_open_documents,
        id,
        &alias,
        MessageCatalog::new(crate::workbench::UiTextLocale::EnglishUnitedStates),
    )
    .expect("the library opens");
    let index =
        super::super::language::project_index_now(&harness.model, &mut harness.state.netlist)
            .expect("the deck is indexed");
    let definitions = index.definitions_in(&checked);
    let nch = definitions
        .iter()
        .find(|definition| definition.name == "nch")
        .expect("the model in the included library");
    assert_eq!(
        nch.location.dependency_identity.as_deref(),
        Some(alias.to_string_lossy().as_ref())
    );
}

/// The parameter `gain` a line at the end of the deck in front reads: its
/// value, and the file that gives it.
fn gain_in_force(harness: &mut SourceHarness) -> (String, String) {
    let index =
        super::super::language::project_index_now(&harness.model, &mut harness.state.netlist)
            .expect("the deck is indexed");
    let gain = index
        .parameters_visible_at(None, 1)
        .into_iter()
        .find(|parameter| parameter.name() == "gain")
        .expect("the deck defines gain");
    let messages = MessageCatalog::new(crate::workbench::UiTextLocale::EnglishUnitedStates);
    (
        gain.detail().into_owned(),
        index.file_name(gain.file(), messages).into_owned(),
    )
}

/// A file's definitions stand where the line that includes the file does,
/// a file it includes in turn among them, whether tabs hold the files or
/// not. The last definition of a parameter is the one a run reads.
#[test]
fn a_parameter_is_bound_where_the_deck_reads_its_file() {
    let first = "bench\n.include stage.inc\n.param gain=2\nR1 a 0 {gain}\nV1 a 0 1\n.op\n.end\n";
    let last = "bench\n.param gain=2\n.include stage.inc\nR1 a 0 {gain}\nV1 a 0 1\n.op\n.end\n";
    let folder = Folder::new("order");
    folder.write("inner.inc", ".param gain=7\n");
    let stage = folder.write("stage.inc", ".param gain=6\n.include inner.inc\n");
    let path = folder.write("top.cir", first);
    let own = ("2".to_owned(), "top.cir".to_owned());
    let nested = ("7".to_owned(), "inner.inc".to_owned());
    for (text, binding) in [(first, &own), (last, &nested)] {
        let mut harness = opened(&path, text);
        assert_eq!(deck(&harness).read_includes.len(), 2);
        assert_eq!(gain_in_force(&mut harness), *binding, "{text}");
        let id = deck(&harness).id;
        crate::workbench::documents::deck_files::show_include(
            &mut harness.model,
            &mut harness.state.netlist,
            &mut harness.state.netlist_open_documents,
            id,
            &stage,
            MessageCatalog::new(crate::workbench::UiTextLocale::EnglishUnitedStates),
        )
        .expect("the include opens");
        assert_eq!(deck(&harness).includes.len(), 1, "a tab holds stage.inc");
        assert_eq!(gain_in_force(&mut harness), *binding, "{text}");
    }
}
