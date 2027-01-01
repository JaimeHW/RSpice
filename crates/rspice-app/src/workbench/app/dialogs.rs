//! Modal dialogs.
//!
//! One module per dialog, each owning its own state struct and rendering.
//! Each feature keeps its dialogs' state in its slot
//! ([`crate::workbench::slots`]), and `AppState::dialog_modal_open` reads
//! them all so a single read answers whether any modal owns input this
//! frame; the dialogs themselves never inspect each other.

mod close_while_keeping_results;
pub(in crate::workbench) mod help;
mod quit_while_saving;
pub(in crate::workbench) mod quit_while_sending;
pub(in crate::workbench) mod state;
