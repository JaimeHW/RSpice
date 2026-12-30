//! Choosing the symbol source file, through the picker every import shares.

use egui::{Context, Id};
use rspice_design::foreign_schematic::decode_foreign_text;

use super::state::SymbolImportDialogState;
use crate::io::file_exchange::{self, FileKind, MAX_SYMBOL_DEFINITION_IMPORT_BYTES};

const SYMBOL_SOURCE: FileKind = FileKind {
    label: "LTspice symbol",
    extensions: &["asy"],
    subject: "The symbol file",
    fallback_name: "symbol.asy",
};

fn exchange() -> Id {
    Id::new("import-ltspice-symbol-source")
}

/// Ask for the symbol's file, which [`take_symbol_source`] takes up.
pub(super) fn pick_symbol_source(ctx: &Context) {
    let limit = MAX_SYMBOL_DEFINITION_IMPORT_BYTES as usize;
    // Refused only while a picker is open, which is what the press asked for.
    let _ = file_exchange::open_binary_file(ctx, exchange(), SYMBOL_SOURCE, limit);
}

/// Take the file the reader chose, once it is read.
pub(super) fn take_symbol_source(draft: &mut SymbolImportDialogState, ctx: &Context) {
    let file = match file_exchange::take_opened_binary(ctx, exchange()) {
        None | Some(Ok(None)) => return,
        Some(Err(reason)) => return draft.refuse_source(reason),
        Some(Ok(Some(file))) => file,
    };
    let text = decode_foreign_text(&file.bytes);
    match file.folder {
        Some(folder) => draft.accept_file(&folder.join(file.name), text),
        None => draft.accept_source(file.name, text),
    }
}

/// Leave a file still being chosen unread: the form it was for is closed.
pub(super) fn discard_symbol_source(ctx: &Context) {
    file_exchange::discard_exchange(ctx, exchange());
}
