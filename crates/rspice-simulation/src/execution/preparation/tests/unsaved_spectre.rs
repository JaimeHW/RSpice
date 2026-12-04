//! A Spectre deck with no file is read from memory under a placeholder
//! name, which nothing the reader sees names: its refusals give the line,
//! and its title names no path. A Spectre root's warnings, saved or not,
//! name the root's own lines, not the lines of the titled deck it runs.
use super::*;
use crate::execution::PreparedRunAuthorization;

/// `source` prepared as a deck with no file.
fn unsaved(source: &str) -> Result<PreparedRunSnapshot, PreparationError> {
    let fixture = ManualDeckFixture::default();
    build_prepared_manual_deck(
        &fixture.inputs(),
        ManualSourceInputs {
            source,
            origin: None,
            stored: None,
        },
    )
}

#[test]
fn a_spectre_deck_with_no_file_names_its_lines_and_no_path() {
    // Line 3 is a SPICE card inside Spectre, with no return to SPICE.
    let error = unsaved("simulator lang=spectre\nV1 (a 0) vsource dc=1\n.op\n")
        .expect_err("the SPICE card is refused");
    assert_eq!(error.line(), Some(3), "{error}");
    assert!(error.message().contains(".op"), "{error}");
    assert!(!error.message().contains("/deck"), "{error}");
    let snapshot = unsaved(
        "simulator lang=spectre\nV1 (a 0) vsource dc=1\nR1 (a 0) resistor r=1k\n\
         simulator lang=spice\n.op\n",
    )
    .unwrap_or_else(|error| panic!("the deck prepares: {error}"));
    let executable = snapshot.executable_netlist();
    assert!(executable.starts_with("Spectre deck\n"), "{executable}");
    assert!(!executable.contains("/deck"), "{executable}");
}

/// The deck route writes a title before a Spectre root, yet a warning names
/// the root's own line, in a `.scs` file with no language line and in a deck
/// with no file; the engine's repeat of it, counted on the titled deck, reads
/// the same, so the Console can leave the repeat out.
#[test]
fn a_spectre_roots_warnings_name_its_own_lines() {
    const UNKNOWN: &str = "unknown .options key 'FROBNICATE' ignored";
    let fixture = ManualDeckFixture::default();
    let path = std::env::temp_dir()
        .join("rspice-spectre-warnings")
        .join("deck.scs");
    // Line 4 of the file.
    let saved = build_prepared_manual_deck(
        &fixture.inputs(),
        manual(
            "V1 (a 0) vsource dc=1\nR1 (a 0) resistor r=1k\nsimulator lang=spice\n\
             .options frobnicate=1\n.op\n",
            &path,
        ),
    )
    .unwrap_or_else(|error| panic!("the file prepares: {error}"));
    // Line 5 of the deck.
    let unsaved = unsaved(
        "simulator lang=spectre\nV1 (a 0) vsource dc=1\nR1 (a 0) resistor r=1k\n\
         simulator lang=spice\n.options frobnicate=1\n.op\n",
    )
    .unwrap_or_else(|error| panic!("the deck prepares: {error}"));
    for (snapshot, line) in [(saved, 4), (unsaved, 5)] {
        let advised = format!("line {line}: {UNKNOWN}");
        let advisories = snapshot.metadata().advisories;
        assert_eq!(
            advisories
                .iter()
                .filter(|advisory| advisory.contains("FROBNICATE"))
                .collect::<Vec<_>>(),
            [&advised],
            "{advisories:?}"
        );
        let task = PreparedRunAuthorization::default()
            .authorize_campaign_member(snapshot)
            .unwrap()
            .into_tasks()
            .pop_front()
            .expect("the deck runs its operating point");
        let locator = task
            .resolve_dependency_artifacts(&Default::default())
            .unwrap()
            .source_locator();
        assert_eq!(
            locator.locate_warning(format!("line {}: {UNKNOWN}", line + 1)),
            advised
        );
    }
}
