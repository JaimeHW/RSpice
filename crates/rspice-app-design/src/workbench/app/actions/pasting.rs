//! Paste, from this window or from another.
//!
//! Copy keeps what it took in the window and puts it on the platform's
//! clipboard as text. Paste reads that text first, so what another RSpice
//! window copied pastes here, checked as a file is before it goes near the
//! drawing. Text of any other program is left alone, and Paste takes what
//! this window's Copy kept.

use egui::Context;
use rspice_design::copied_text;
use rspice_design::schematic::clipboard::ClipboardData;
use rspice_design::stimulus_library::exchange::EXCHANGE_FORMAT;
use rspice_schematic_editor::symbol_editor::session::SymbolClipboard;

use super::stimulus;
use super::symbol::paste_symbol_shape;
use crate::state::Point;
use crate::workbench::app::dialogs::selection::commands::paste_schematic_clipboard;
use crate::workbench::app_state::Model;
use crate::workbench::framework::requests::{ClipboardText, ReadClipboard};
use crate::workbench::framework::system_clipboard::ClipboardAnswer;
use crate::workbench::slots::DesignState;
use crate::workbench::state::{WorkbenchSession, Workspace};
use rspice_app_workbench::workbench::text_editor::virtual_text_editor::paste_refused_text;

/// What a Paste puts its objects into.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PasteInto {
    Schematic,
    Symbol,
    StimulusLibrary,
}

/// A Paste waiting for the platform's clipboard to say what it holds.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WaitingPaste {
    into: PasteInto,
    /// Where it was asked for, `None` for wherever the pointer is.
    at: Option<Point>,
    workspace: Workspace,
    view: String,
}

/// Put the text of what Copy or Cut took on the platform's clipboard.
pub(crate) fn offer_copy(text: Result<String, String>, wb: &mut WorkbenchSession) {
    match text {
        Ok(text) => wb.outbox.push(ClipboardText(text)),
        Err(error) => wb.prompt_warning(format!(
            "What was copied pastes in this window only: it cannot be written as text ({error})."
        )),
    }
}

/// Paste into `into`, at `at` or at the pointer. The key that pastes brought
/// what the platform's clipboard holds; any other Paste asks for it, and
/// [`answer_paste`] carries it out. `modal_open` is whether anything holding
/// the application modal is open.
pub(crate) fn start_paste(
    design: &mut DesignState,
    model: &mut Model,
    wb: &mut WorkbenchSession,
    into: PasteInto,
    at: Option<Point>,
    modal_open: bool,
) {
    if let Some(answer) = wb.clipboard.brought.take() {
        paste(design, model, wb, into, at, &answer, modal_open);
        return;
    }
    design.waiting_paste = Some(WaitingPaste {
        into,
        at,
        workspace: wb.workspace,
        view: model.workspace.content.active_key(),
    });
    wb.outbox.push(ReadClipboard);
}

/// Carry out the Paste that waited for `answer`, unless the reader has gone
/// elsewhere since.
pub fn answer_paste(
    ctx: &Context,
    design: &mut DesignState,
    model: &mut Model,
    wb: &mut WorkbenchSession,
    answer: &ClipboardAnswer,
    modal_open: bool,
) {
    let Some(waiting) = design.waiting_paste.take() else {
        return;
    };
    if modal_open
        || waiting.workspace != wb.workspace
        || waiting.view != model.workspace.content.active_key()
    {
        return;
    }
    if *answer == ClipboardAnswer::Refused && nothing_kept(design, waiting.into) {
        wb.prompt_warning(paste_refused_text(ctx, wb.messages()));
        return;
    }
    paste(
        design,
        model,
        wb,
        waiting.into,
        waiting.at,
        answer,
        modal_open,
    );
}

fn paste(
    design: &mut DesignState,
    model: &mut Model,
    wb: &mut WorkbenchSession,
    into: PasteInto,
    at: Option<Point>,
    answer: &ClipboardAnswer,
    modal_open: bool,
) {
    if let ClipboardAnswer::Text(text) = answer
        && !wb.clipboard.is_own(text)
        && let Err(refusal) = keep_copied(design, text)
    {
        wb.prompt_warning(refusal);
        return;
    }
    if nothing_kept(design, into) {
        wb.prompt_warning("The clipboard holds nothing that can be pasted here.");
        return;
    }
    match into {
        PasteInto::Schematic => {
            paste_schematic_clipboard(design.floating_copy_parts(), model, wb, at);
        }
        PasteInto::Symbol => paste_symbol_shape(
            &mut design.symbol,
            model,
            wb,
            at.map(|at| (f64::from(at.x), f64::from(at.y)))
                .or(design.canvas_hover),
            design.canvas_view_center,
            modal_open,
        ),
        PasteInto::StimulusLibrary => {
            let clipboard = design.stimulus_clipboard.clone();
            stimulus::paste_stimuli(
                clipboard.as_deref(),
                &mut design.stimulus_exchange,
                stimulus::LibraryParts {
                    selection: &mut design.selected_stimulus_definition,
                    editor: &mut design.stimulus_editor,
                    browser: &mut design.stimulus_browser,
                },
                model,
                wb,
            );
        }
    }
}

/// Keep what `text` holds in place of what Copy last kept, or say why it
/// cannot be pasted. Text RSpice did not write changes nothing.
fn keep_copied(design: &mut DesignState, text: &str) -> Result<(), String> {
    if let Some(copy) = ClipboardData::from_text(text) {
        design.schematic_clipboard = copy?;
    } else if let Some(copy) = SymbolClipboard::from_text(text) {
        design.symbol.editor.clipboard = copy?;
    } else if copied_text::is_of(EXCHANGE_FORMAT, text) {
        design.stimulus_clipboard = Some(text.to_owned());
    }
    Ok(())
}

fn nothing_kept(design: &DesignState, into: PasteInto) -> bool {
    match into {
        PasteInto::Schematic => design.schematic_clipboard.is_empty(),
        PasteInto::Symbol => design.symbol.editor.clipboard.is_empty(),
        PasteInto::StimulusLibrary => design.stimulus_clipboard.is_none(),
    }
}
