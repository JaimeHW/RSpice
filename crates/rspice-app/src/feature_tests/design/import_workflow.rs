//! Import LTspice symbol driven through a whole application: a vendor's
//! `.asy` binds the subcircuit it names, through its pins in `SpiceOrder`,
//! and the cell it makes is a part the shelf places.

use std::path::{Path, PathBuf};

use egui::accesskit::Role;

use crate::feature_tests::replay::Replay;
use rspice_app_design::workbench::app::dialogs::symbol_definition::import_workflow::{
    IMPORT, TITLE, import_candidate,
};
use rspice_app_design::workbench::app::dialogs::symbol_definition::open_symbol_import_dialog;
use rspice_app_state::state::{CellViewRef, SymbolSourceContract};

/// A directory of its own holding the vendor's model file.
struct Vendor(PathBuf);

impl Vendor {
    fn new() -> Self {
        let dir = std::env::temp_dir().join(format!(
            "rspice-asy-import-{}-{}",
            std::process::id(),
            uuid::Uuid::new_v4()
        ));
        std::fs::create_dir_all(&dir).expect("fixture directory");
        std::fs::write(
            dir.join("testamp.lib"),
            "* RSpice test amplifier\n\
             .subckt TESTAMP 1 2 99 50 45\n\
             E1 45 0 1 2 1e5\n\
             R1 99 50 1meg\n\
             .ends TESTAMP\n",
        )
        .expect("model file");
        Self(dir)
    }

    fn model_file(&self) -> PathBuf {
        self.0.join("testamp.lib")
    }
}

impl Drop for Vendor {
    fn drop(&mut self) {
        std::fs::remove_dir_all(&self.0).ok();
    }
}

/// The vendor's symbol for `TESTAMP`: an amplifier whose pins are named
/// as LTspice names them.
fn testamp_asy() -> String {
    let mut asy = "Version 4\nSymbolType CELL\n\
                   LINE Normal -32 -32 32 0\nLINE Normal -32 32 32 0\n\
                   LINE Normal -32 -32 -32 32\n\
                   SYMATTR Prefix X\nSYMATTR SpiceModel TESTAMP\n\
                   SYMATTR ModelFile lib/sub/testamp.lib\n"
        .to_owned();
    for (order, (name, x, y)) in [
        ("In+", -48, 16),
        ("In-", -48, -16),
        ("V+", 0, -48),
        ("V-", 0, 48),
        ("OUT", 48, 0),
    ]
    .into_iter()
    .enumerate()
    {
        asy.push_str(&format!(
            "PIN {x} {y} NONE 0\nPINATTR PinName {name}\nPINATTR SpiceOrder {}\n",
            order + 1
        ));
    }
    asy
}

/// An open project whose model libraries hold the vendor's `TESTAMP`, with
/// Import LTspice symbol open on its library.
fn importing(model_file: &Path) -> Replay {
    let mut replay = Replay::new();
    let state = &mut replay.app.state;
    state
        .model
        .model_library_manager
        .load_library_file(model_file, None)
        .expect("model library imports");
    open_symbol_import_dialog(
        &mut state.design.symbol_import,
        &state.model,
        &mut state.workbench,
        &state.platform,
    );
    assert!(state.design.symbol_import.open);
    replay
}

/// The symbol binds the subcircuit its `SpiceModel` names, its terminals
/// its own pins in `SpiceOrder`; Import makes the cell, opens its symbol,
/// and the shelf places it.
#[test]
fn an_ltspice_symbol_makes_a_part_bound_to_the_subcircuit_it_names() {
    let vendor = Vendor::new();
    let mut replay = importing(&vendor.model_file());
    let draft = &mut replay.app.state.design.symbol_import;
    draft.accept_source("testamp.asy".to_owned(), testamp_asy());
    assert_eq!(
        draft.cell_name, "testamp",
        "the cell is named after the file"
    );
    let library = draft.library.clone();

    let preview = import_candidate(draft, &replay.app.state.model)
        .expect("the symbol binds the model it names");
    let SymbolSourceContract::Model { model, ports } = &preview.definition.source;
    assert_eq!(model.model, "TESTAMP");
    assert_eq!(
        ports
            .iter()
            .map(|port| port.name.as_str())
            .collect::<Vec<_>>(),
        ["In_p", "In_n", "V_p", "V_n", "OUT"]
    );

    let shown = replay.frames(Vec::new());
    assert!(
        shown
            .iter()
            .any(|control| control.role == Role::Dialog && control.label == TITLE)
    );
    assert!(
        shown
            .iter()
            .any(|control| control.value == "Preview: the symbol, 5 pins"),
        "the form draws the symbol before it is made"
    );
    replay.click(IMPORT, Role::Button);

    let state = &replay.app.state;
    assert!(!state.design.symbol_import.open, "the import finished");
    let symbol = CellViewRef::new(&library, "testamp", "symbol");
    assert_eq!(state.model.workspace.content.active_view, symbol);
    let part = rspice_app_state::state::library_cell_placement_candidates(
        &state.model.library_manager,
        &state.model.workspace,
    )
    .into_iter()
    .find(|candidate| candidate.library == library && candidate.cell == "testamp")
    .expect("the shelf offers the new part");
    assert!(part.ready, "{}", part.unavailable_reason);
    assert_eq!(
        part.binding.terminal_order,
        ["In_p", "In_n", "V_p", "V_n", "OUT"]
    );
}

/// A symbol naming a model no library holds is refused by name, with the
/// file to add; a cell of the name is never overwritten.
#[test]
fn an_import_is_refused_for_a_model_not_loaded_or_a_cell_that_exists() {
    let vendor = Vendor::new();
    let mut replay = importing(&vendor.model_file());
    let state = &mut replay.app.state;
    state.design.symbol_import.accept_source(
        "missing.asy".to_owned(),
        testamp_asy().replace("TESTAMP", "MISSING"),
    );
    let unresolved = import_candidate(&state.design.symbol_import, &state.model)
        .err()
        .expect("an unloaded model is named");
    assert!(
        unresolved.contains("MISSING") && unresolved.contains("testamp.lib"),
        "{unresolved}"
    );

    let library = state.design.symbol_import.library.clone();
    state
        .model
        .library_manager
        .get_library_mut(&library)
        .expect("the project library")
        .add_cell(rspice_app_state::state::Cell::new("testamp"));
    state
        .design
        .symbol_import
        .accept_source("testamp.asy".to_owned(), testamp_asy());
    let refusal = import_candidate(&state.design.symbol_import, &state.model)
        .err()
        .expect("an existing cell is refused");
    assert_eq!(
        refusal,
        format!("{library} already has a cell testamp: choose another name.")
    );
}

/// File > Import > LTspice symbol (.asy)... opens Import LTspice symbol,
/// drawn in the frame that chose it, on a library the reader may write.
#[test]
fn file_import_ltspice_symbol_opens_the_importer() {
    let mut replay = Replay::new();
    replay.click("File", Role::MenuItem);
    replay.click("Import", Role::MenuItem);
    replay.click("LTspice symbol (.asy)\u{2026}", Role::MenuItem);
    let shown = replay.frames(Vec::new());
    assert!(
        shown
            .iter()
            .any(|control| control.role == Role::Dialog && control.label == TITLE),
        "the importer is drawn"
    );
    let draft = &replay.app.state.design.symbol_import;
    assert!(draft.open);
    assert!(
        replay
            .app
            .state
            .model
            .library_manager
            .get_library(&draft.library)
            .is_some_and(|library| !library.read_only),
        "it imports into a library the reader may write"
    );
}
