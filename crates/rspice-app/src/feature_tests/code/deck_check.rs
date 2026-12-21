//! The check of a deck's files, as the Netlist page shows it: each finding on
//! the line of the card it is about, in the deck and in an include, and an
//! include read from its first line, as the deck that includes it reads it.

#![cfg(not(target_arch = "wasm32"))]

use super::netlist_workflow::{Folder, app_with_deck};
use crate::workbench::RSpiceApp;
use crate::workbench::app::veriloga_design_tests::{DESKTOP, frame, themed_context};
use rspice_app_code::workbench::documents::deck_files;
use rspice_app_state::workbench::workspace::Workspace;
use rspice_ui_kit::raster::HeadlessContext as _;
use rspice_vocabulary::diagnostics::DiagnosticSeverity;

/// The errors the check of the file in front found, each its line (from 0)
/// and its words.
fn errors(app: &RSpiceApp) -> Vec<(Option<usize>, String)> {
    app.state
        .code
        .netlist
        .diagnostics
        .iter()
        .filter(|finding| finding.is_current() && finding.severity == DiagnosticSeverity::Error)
        .map(|finding| (finding.line, finding.message.clone()))
        .collect()
}

/// Frames well after the last edit, so the file in front is checked as it
/// stands.
fn checked(app: &mut RSpiceApp) {
    let ctx = themed_context();
    frame(&ctx, app, DESKTOP);
    for time in [100.0, 100.5, 101.0] {
        let _ = ctx.run_headless(
            egui::RawInput {
                screen_rect: Some(egui::Rect::from_min_size(egui::Pos2::ZERO, DESKTOP)),
                time: Some(time),
                ..Default::default()
            },
            |ui| {
                app.prepare_frame(ui.ctx());
                app.render_frame_chrome(ui);
                app.render_frame_dialogs(ui.ctx());
            },
        );
    }
}

/// The page showing the deck `deck`, which includes `models.inc` holding
/// `include`, checked.
fn checked_deck(deck: &str, include: &str) -> (Folder, RSpiceApp) {
    let folder = Folder::new();
    folder.write("models.inc", include);
    let path = folder.write("main.cir", deck);
    let mut app = app_with_deck(&path);
    app.state.workbench.activate(Workspace::Netlist);
    checked(&mut app);
    (folder, app)
}

/// The include brought to the front on its own tab, and checked.
fn checked_include(folder: &Folder, app: &mut RSpiceApp) {
    let state = &mut app.state;
    let deck_id = state.code.netlist.decks.first().expect("a deck is open").id;
    deck_files::show_include(
        &mut state.model,
        &mut state.code.netlist,
        &mut state.code.netlist_open_documents,
        &mut state.runs,
        deck_id,
        &folder.0.join("models.inc"),
        state.workbench.messages(),
    )
    .expect("the include opens");
    checked(app);
    assert!(app.state.code.netlist.front.include().is_some());
}

/// A card short of a node below an include is marked on its own line, and
/// the card under it is not: the line used to be counted with the include's
/// lines read in, which marked `X1` on line 10 for the `R2` on line 9.
#[test]
fn a_short_card_below_an_include_is_marked_on_its_own_line() {
    let (_folder, app) = checked_deck(
        "* amplifier test bench\n.include models.inc\n.param rload=10k\n\
         V1 in 0 SIN(0 1 1k)\nR1 in a 1k\nD1 a out dmod\nRL out 0 {rload}\nC1 out 0 1n\n\
         R2 out\nX1 out filt rc\n.subckt rc a b\nR1 a b 1k\nC1 b 0 1n\n.ends rc\n\
         .tran 10u 5m\n.end\n",
        "* models\n.model dmod d\n",
    );
    assert_eq!(
        errors(&app),
        [(Some(8), "'R2' is missing a node name.".to_owned())]
    );
}

/// An include is checked from its first line, which is a card like any
/// other: a subcircuit, model cards, a device or a comment first. A deck's
/// first line is its title, so an include read as a deck lost its first card,
/// and one that opens with `.subckt` failed on its `.ends`. Each include
/// ends with a card short of a node, which is the one error found.
#[test]
fn an_include_is_checked_from_its_first_line() {
    const DECK: &str = "* bench\n.include models.inc\nV1 in 0 1\nR1 in 0 1k\n.op\n.end\n";
    for (include, last) in [
        (".subckt rc a b\nR1 a b 1k\nC1 b 0 1n\n.ends rc\n", 4),
        (".model dmod d\n.model dbig d is=1e-12\n", 2),
        ("R9 in 0 1k\n", 1),
        ("* models\n.model dmod d\n", 2),
    ] {
        let (folder, mut app) = checked_deck(DECK, &format!("{include}R7 in\n"));
        checked_include(&folder, &mut app);
        assert_eq!(
            errors(&app),
            [(Some(last), "'R7' is missing a node name.".to_owned())],
            "{include:?}"
        );
    }

    let (folder, mut app) = checked_deck(DECK, "R9 in\nR8 in 0 1k\n");
    checked_include(&folder, &mut app);
    assert_eq!(
        errors(&app),
        [(Some(0), "'R9' is missing a node name.".to_owned())],
        "the first line of an include is a card the check reads"
    );
}
