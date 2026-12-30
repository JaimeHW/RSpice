//! Virtualized, language-neutral source editor widget.
//!
//! The widget paints only a bounded row/column viewport backed by
//! [`TextDocumentModel`]. It owns multi-cursor/column selection, transactional
//! editing, folding, clipboard, keyboard navigation, and IME composition while
//! callers retain application-level document identity and persistence.

mod accessibility;
mod block_comment;
mod cells;
mod context_menu;
mod find_bar;
mod keymap;
mod pairs;
mod touch;
mod view;
mod wrap;

pub use accessibility::bounded_accessible_text;
#[cfg(any(test, feature = "test-support", target_arch = "wasm32"))]
pub use accessibility::speak_caret_lines;
use accessibility::{consume_accesskit_text_selection, update_accesskit_text_state};
use context_menu::{context_menu_id, take_menu_keys};
pub use context_menu::{context_menu_may_show, context_menu_open};
pub use find_bar::FindInFiles;
pub use find_bar::queue_open as queue_find_bar;
pub use view::EditorView;
pub use view::{queue_top_line, queue_view, shown_lines};

/// The search field of the find bar over the editor `editor_id`, which has
/// the keyboard while the reader types a search.
pub fn find_field_id(editor_id: egui::Id) -> egui::Id {
    editor_id.with("find-bar-query")
}
use keymap::{KeyAction, Motion, Reach};

use std::ops::Range;
use std::sync::Arc;

use egui::{Color32, FontId, Key, Modifiers, Response, Sense, Stroke, Ui, Vec2};

use crate::state::TextSnapshot;
use crate::ui::widgets::{Problem, paint_problem_mark};

use super::text_document_model::{Keystroke, TextDocumentModel, TextSelection};
use super::text_editor_commands::{
    EditorSyntax, Indentation, apply_structural_command, leading_blanks, publish_caret_line,
    take_queued_caret_char_index, take_queued_caret_position, take_queued_standard_command,
    take_queued_structural_command, take_queued_text_replacement, take_queued_view_command,
    veriloga_blocks::{
        dedent_after_typing, dedent_closing_word_at_caret, leaves_block_open, veriloga_fold_regions,
    },
};
use crate::workbench::framework::requests::{
    EditorViewCommand, StandardCommand, StructuralCommand,
};

const ROW_OVERSCAN: usize = 4;
const COLUMN_OVERSCAN: usize = 24;
const MAXIMUM_COLUMN_SCAN_LINES_PER_FRAME: usize = 16_384;
const RIGHT_PADDING: f32 = 24.0;
const BOTTOM_PADDING: f32 = 32.0;
/// Side of a problem's mark in the gutter at the editor's 17-point row; it
/// grows and shrinks with the row.
const GUTTER_MARK_SIDE: f32 = 8.0;
const GUTTER_MARK_ROW: f32 = 17.0;
/// Room either side of a mark in its lane.
const GUTTER_LANE_PADDING: f32 = 2.5;
/// Width of the change bar an edited line carries at the gutter's edge.
const CHANGE_BAR_WIDTH: f32 = 2.0;
/// Keep the accessibility tree proportional to what assistive technology can
/// use interactively. Exposing an entire release-scale source file would make
/// every caret move rebuild millions of characters of AccessKit state.
const MAX_ACCESSIBLE_LINE_CHARS: usize = 512;
const MAX_ACCESSIBLE_DIAGNOSTIC_CHARS: usize = 384;
/// Rows and columns kept between a caret that moved and the viewport's edge.
const REVEAL_MARGIN_ROWS: f32 = 2.0;
const REVEAL_MARGIN_COLUMNS: f32 = 4.0;
/// How long the announcement of a Tab mode change stays in the tree.
const TAB_MODE_ANNOUNCEMENT_SECONDS: f64 = 5.0;

/// Text an input method is composing. It is shown in the text and is no part
/// of it: the owner is told of the text once the method commits it.
#[derive(Clone)]
struct ImeComposition {
    /// The document without the composed text, which each step of the
    /// composition, and its end, starts from.
    before: TextDocumentModel,
    preedit_ranges: Vec<Range<usize>>,
    active_range: Option<Range<usize>>,
}

#[derive(Clone)]
struct VirtualEditorSession {
    model: TextDocumentModel,
    bound_revision: u64,
    maximum_cells: usize,
    maximum_column_scan: Option<MaximumColumnScan>,
    /// The display cell vertical moves keep the carets in.
    preferred_column: Option<usize>,
    drag_anchor: Option<(usize, usize)>,
    column_drag: bool,
    ime: Option<ImeComposition>,
    /// An undo or redo this frame asked for that the editor's own history
    /// could not answer, for the owner to step a history of its own.
    unanswered_history: Option<StandardCommand>,
    /// The owner keeps the document's one history: the editor answers no
    /// undo or redo itself.
    owner_history: bool,
    /// The scroll area drawn last frame and its viewport's size, so a key
    /// can move the view in the same frame it moves the caret.
    scroll_id: Option<egui::Id>,
    viewport_size: Option<Vec2>,
    /// When the primary caret last moved. The blink restarts from it, so a
    /// caret is drawn the moment it arrives.
    caret_moved_at: f64,
    touch: touch::TouchGesture,
    find: find_bar::FindBar,
    /// The rows the text is laid into, one a line or wrapped.
    rows: wrap::Rows,
    /// Where a view handed back from an earlier launch scrolled the text,
    /// until the next frame scrolls there.
    restore_scroll: Option<Vec2>,
    /// The regions the text folds into, for the gutter's fold control.
    fold_regions: Option<FoldRegions>,
    /// The bracket or block word the caret stands at and its other end.
    pairs: pairs::PairFinder,
    /// The step the text is indented by, read from it when the editor
    /// takes a text from its owner.
    indentation: Indentation,
}

/// The regions a text folds into, found for one revision of it in one
/// syntax and kept until either changes.
#[derive(Clone)]
struct FoldRegions {
    revision: u64,
    syntax: EditorSyntax,
    /// Each region's first line and the line after its last.
    regions: Vec<(usize, usize)>,
}

/// How a caret that moved is brought into view.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Reveal {
    /// Scroll as little as keeps the caret a margin inside the viewport.
    Nearest,
    /// Leave a caret already in view alone; centre one that is not.
    CenterIfOutside,
}

/// What the keyboard and text input of one frame did besides editing.
#[derive(Default)]
struct InputOutcome {
    caret_moved: bool,
    /// Rows the view scrolls by with the caret, for PageUp and PageDown.
    page_rows: isize,
    release_focus: bool,
    /// Escape took back carets or a selection: the key is used up, and what
    /// holds the page leaves it alone.
    escape_used: bool,
    toggle_tab_moves_focus: bool,
    /// Text was typed or pasted into a document that cannot be edited.
    refused_edit: bool,
}

/// What a key press needs to know about the editor it lands in.
struct KeyContext {
    os: egui::os::OperatingSystem,
    editable: bool,
    syntax: EditorSyntax,
    page_rows: usize,
    tab_moves_focus: bool,
    /// When the keys arrived, in seconds: keystrokes without a pause between
    /// them are one undo step.
    now: f64,
}

#[derive(Clone, Copy)]
struct MaximumColumnScan {
    model_revision: u64,
    next_line: usize,
    maximum_cells: usize,
}

impl VirtualEditorSession {
    /// The document as its owner is told of it: without text an input
    /// method is still composing.
    fn settled(&mut self) -> &mut TextDocumentModel {
        match &mut self.ime {
            Some(composition) => &mut composition.before,
            None => &mut self.model,
        }
    }
}

/// End the composition an input method left open, if any, and take its
/// unfinished text out: what comes next edits the document, never the text
/// the composition began in. The method is told, so that it does not go on
/// with text that is gone.
fn end_composition(ui: &Ui, session: &mut VirtualEditorSession) {
    if let Some(composition) = session.ime.take() {
        session.model = composition.before;
        ui.memory_mut(egui::Memory::interrupt_ime);
    }
}

impl Default for VirtualEditorSession {
    fn default() -> Self {
        Self {
            model: TextDocumentModel::from_source(""),
            bound_revision: u64::MAX,
            maximum_cells: 0,
            maximum_column_scan: None,
            preferred_column: None,
            drag_anchor: None,
            column_drag: false,
            ime: None,
            unanswered_history: None,
            owner_history: false,
            scroll_id: None,
            viewport_size: None,
            caret_moved_at: 0.0,
            touch: touch::TouchGesture::default(),
            find: find_bar::FindBar::default(),
            rows: wrap::Rows::default(),
            restore_scroll: None,
            fold_regions: None,
            pairs: pairs::PairFinder::default(),
            indentation: Indentation::default(),
        }
    }
}

#[derive(Clone)]
pub struct VirtualEditorStyle<'a> {
    pub accessible_label: &'a str,
    pub messages: crate::workbench::localization::MessageCatalog,
    pub font: FontId,
    pub line_height: f32,
    pub gutter_width: f32,
    pub code_left_padding: f32,
    pub background: Color32,
    pub hover_background: Color32,
    pub active_background: Color32,
    pub selection_background: Color32,
    pub text: Color32,
    pub text_dim: Color32,
    pub text_faint: Color32,
    pub border: Color32,
    pub accent: Color32,
    pub error: Color32,
    pub warning: Color32,
    pub edited_lines: &'a std::collections::HashSet<usize>,
    pub cross_probe_line: Option<usize>,
    /// The stretches of text findings cover, by line, each underlined in
    /// the shape of its severity.
    pub marks: &'a [SourceMark],
    /// The findings were made before the latest edits: their marks are
    /// drawn dimmed.
    pub marks_outdated: bool,
    /// Each place the name the reader went to is written, by line, boxed
    /// behind its text.
    pub occurrences: &'a [SourceSpan],
    /// The document's owner keeps its one history, which the editor's
    /// changes join: Undo and Redo are reported to it, never taken here.
    pub owner_history: bool,
    /// The owner searches its other files too: the find bar offers Find in
    /// all files, which the output hands back.
    pub find_in_files: bool,
}

/// The stretch of one line a finding covers.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SourceMark {
    /// Zero-based logical line.
    pub line: usize,
    /// Character columns on the line. An empty stretch, a finding at the
    /// end of a line, is marked one character wide.
    pub columns: std::ops::Range<usize>,
    pub severity: rspice_vocabulary::diagnostics::DiagnosticSeverity,
}

/// A stretch of one line: a place a name is written.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SourceSpan {
    /// Zero-based logical line.
    pub line: usize,
    /// Character columns on the line.
    pub columns: std::ops::Range<usize>,
}

/// How much of its ink an outdated finding's mark keeps.
const OUTDATED_MARK_OPACITY: f32 = 0.45;
/// How far in from the view's edge a line that runs past it fades.
const EDGE_FADE_WIDTH: f32 = 28.0;
/// How fast a drag held past the top or the bottom of the view scrolls the
/// source, in points a second for each point the pointer is past the edge,
/// counting a line besides so it scrolls the moment it leaves.
const DRAG_SCROLL_RATE: f32 = 8.0;

/// A row the viewport is about to paint, for the language service that lays
/// it out. Colour is read from the line's start, never from where the view
/// starts: a service reads [`LayoutRow::line`] and lays out the part shown
/// with [`LayoutRow::shown_part`].
pub struct LayoutRow<'a> {
    /// The row's text from `first_column`, as wide as the viewport needs.
    pub text: &'a str,
    pub logical_line: usize,
    /// The character column `text` starts at.
    pub first_column: usize,
    /// The whole document, for a reading that carries from line to line.
    pub document: &'a TextDocumentModel,
}

impl LayoutRow<'_> {
    /// The whole line the row shows part of.
    pub fn line(&self) -> String {
        self.document
            .line_content_char_range(self.logical_line)
            .map(|range| self.document.text_range(range))
            .unwrap_or_default()
    }

    /// Where in `line`, the row's whole line, the part the row shows is, in
    /// bytes; `None` when `line` is not the row's line.
    pub fn shown_bytes(&self, line: &str) -> Option<Range<usize>> {
        let start = line
            .char_indices()
            .nth(self.first_column)
            .map_or(line.len(), |(index, _)| index);
        let end = start + self.text.len();
        (line.get(start..end) == Some(self.text)).then_some(start..end)
    }

    /// The part of `job`, laid out for the whole of `line`, that the row
    /// shows, or `job` as it is when `line` is not the row's line.
    pub fn shown_part(&self, line: &str, job: egui::text::LayoutJob) -> egui::text::LayoutJob {
        match self.shown_bytes(line) {
            Some(bytes) if job.text == line => cells::cut(&job, bytes),
            _ => job,
        }
    }
}

pub struct VirtualEditorOutput {
    pub changed: bool,
    /// The change belongs to the undo step of the one before it, as the next
    /// letter of a word does: an owner that keeps the history adds no step.
    pub joins_last_step: bool,
    pub cursor_line: usize,
    /// The caret's character column on its line.
    pub cursor_column: usize,
    pub cursor_char_index: usize,
    /// Character under the pointer in the code well. Gutter, folded-away,
    /// and off-document positions report `None` so language hovers never
    /// guess at a token.
    pub hover_char_index: Option<usize>,
    pub selected_char_range: Option<(usize, usize)>,
    /// Undo or Redo, when it was asked for and the editor's own history had
    /// no step to take. An owner with an older history of its own (a bulk
    /// replace, a rename) steps that one, so the request is never lost.
    pub unanswered_history: Option<StandardCommand>,
    /// A menu's Paste the browser would not give the clipboard to. The
    /// owner tells the reader the keyboard's paste, which it always gives.
    pub paste_refused: bool,
    /// Screen position just below the primary caret, for a popover that has to
    /// point at what is being typed. `None` when the caret's line is scrolled
    /// out of the viewport or folded away — an anchor is only offered when
    /// there is something on screen to anchor to, so a caller never has to
    /// guess a position. Independent of the blink phase.
    pub caret_anchor: Option<egui::Pos2>,
    /// What the editor shows of its document, for a session to keep.
    pub view: EditorView,
    /// The line whose finding mark in the margin is under the pointer: the
    /// owner shows that line's findings.
    pub hovered_problem_line: Option<usize>,
    /// The line whose finding mark in the margin was clicked: the owner
    /// takes the caret to the finding.
    pub clicked_problem_line: Option<usize>,
    /// Text was typed or pasted into a document that cannot be edited: the
    /// owner says why nothing changed.
    pub refused_edit: bool,
    /// Find in all files was pressed in the find bar: the owner lists the
    /// matches in each of its files.
    pub find_in_files: Option<find_bar::FindInFiles>,
    pub response: Response,
}

/// Ctrl+= and Ctrl+- make the text a size larger or smaller. Plus answers too:
/// some keyboards have it without Shift, and the number pad always does.
fn take_zoom_keys(ctx: &egui::Context) {
    let step = ctx.input_mut(|input| {
        let larger = input.consume_key(Modifiers::COMMAND, Key::Equals)
            | input.consume_key(Modifiers::COMMAND, Key::Plus);
        let smaller = input.consume_key(Modifiers::COMMAND, Key::Minus);
        i8::from(larger) - i8::from(smaller)
    });
    if step != 0 {
        crate::workbench::text_editor::editor_font::request_zoom(ctx, step);
    }
}

/// Whether a key read as `down` has gone down since it was last read.
#[cfg(windows)]
pub fn press_begins(ctx: &egui::Context, id: egui::Id, down: bool) -> bool {
    let was_down = ctx.data_mut(|data| {
        let was_down = data.get_temp::<bool>(id).unwrap_or_default();
        data.insert_temp(id, down);
        was_down
    });
    down && !was_down
}

/// Have the editor `editor_id` take its source again the next time it is
/// drawn, as it does when the document's owner publishes a new revision. An
/// owner that refused to store what the editor typed asks for this, so the
/// editor goes back to the stored text, with the history, the caret and the
/// selection it had before the refused edits.
pub fn resynchronize(ctx: &egui::Context, editor_id: egui::Id) {
    let session_id = editor_id.with("virtual-session");
    ctx.data_mut(|data| {
        if let Some(mut session) = data.remove_temp::<VirtualEditorSession>(session_id) {
            session.bound_revision = u64::MAX;
            data.insert_temp(session_id, session);
        }
    });
}

/// The text the editor `editor_id` showed when it was last drawn.
#[cfg(any(test, feature = "test-support"))]
pub fn shown_source(ctx: &egui::Context, editor_id: egui::Id) -> Option<String> {
    ctx.data(|data| {
        data.get_temp::<VirtualEditorSession>(editor_id.with("virtual-session"))
            .map(|session| session.model.to_source())
    })
}

/// How many lines the editor `editor_id` showed when it was last drawn,
/// folded lines not counted.
#[cfg(any(test, feature = "test-support"))]
pub fn shown_line_count(ctx: &egui::Context, editor_id: egui::Id) -> Option<usize> {
    ctx.data(|data| {
        data.get_temp::<VirtualEditorSession>(editor_id.with("virtual-session"))
            .map(|session| session.model.visible_line_count())
    })
}

/// Drop what the editor `editor_id` keeps between frames: its text, its
/// history, its caret and its view. The next time it is drawn it starts
/// again from the text its owner hands it.
pub(crate) fn release(ctx: &egui::Context, editor_id: egui::Id) {
    ctx.data_mut(|data| {
        data.remove::<VirtualEditorSession>(editor_id.with("virtual-session"));
        data.remove::<TextSnapshot>(editor_id.with("owner-text"));
        data.remove::<f64>(editor_id.with("tab-mode-announced-at"));
    });
}

/// Keep, of the editors an owner draws, only those of the documents it
/// still has open: `open` names their editors. The sessions of the others
/// are released, and their ids returned so the owner can drop what it keeps
/// for each beside the session. Called once a frame by the owner, it costs
/// in proportion to the documents open, never to their text.
pub fn retain_sessions(ctx: &egui::Context, owner: egui::Id, open: &[egui::Id]) -> Vec<egui::Id> {
    let known_id = owner.with("editor-sessions");
    let known = ctx
        .data_mut(|data| data.remove_temp::<Vec<egui::Id>>(known_id))
        .unwrap_or_default();
    let closed = known
        .into_iter()
        .filter(|id| !open.contains(id))
        .collect::<Vec<_>>();
    for id in &closed {
        release(ctx, *id);
    }
    ctx.data_mut(|data| data.insert_temp(known_id, open.to_vec()));
    closed
}

/// The text of an owner that keeps it as a string, as the editor
/// `editor_id` takes it. The snapshot is kept between frames and built again
/// only when it is not the owner's text, so an edit the editor made itself
/// costs a comparison, not a copy, and an edit the owner refused gives way to
/// the text the owner kept. The texts are compared, never their revisions:
/// the same document opened again counts its revisions again.
pub fn string_owner_text(ctx: &egui::Context, editor_id: egui::Id, source: &str) -> TextSnapshot {
    ctx.data_mut(|data| data.remove_temp::<TextSnapshot>(editor_id.with("owner-text")))
        .filter(|text| text.equals_str(source))
        .unwrap_or_else(|| TextSnapshot::new(source))
}

/// Keep `text`, the editor's text after a frame, for [`string_owner_text`]
/// to take next frame.
pub fn keep_string_owner_text(ctx: &egui::Context, editor_id: egui::Id, text: TextSnapshot) {
    ctx.data_mut(|data| data.insert_temp(editor_id.with("owner-text"), text));
}

/// Whether the editor takes `key` held with `modifiers` on `os` for an
/// edit or a caret move of its own, before any command could have it.
#[cfg(any(test, feature = "test-support"))]
pub fn keeps_key(os: egui::os::OperatingSystem, key: Key, modifiers: Modifiers) -> bool {
    keymap::key_action(os, key, modifiers).is_some()
}

/// How many editor sessions the context keeps.
#[cfg(any(test, feature = "test-support"))]
pub fn session_count(ctx: &egui::Context) -> usize {
    ctx.data(|data| data.count::<VirtualEditorSession>())
}

/// Show a virtualized source document.
///
/// `source` is the owner's text. The editor takes it again only when its
/// revision changes, and an edit hands back a snapshot of the editor's own
/// text: nothing in proportion to the text is copied either way.
/// `layout_line` receives a bounded horizontal slice of a row, where it starts
/// and the document it belongs to, so a language service can lay it out
/// without constructing a whole-document galley. `line_problem` returns the mark the strongest current diagnostic on
/// a zero-based logical line earns: a warning or an error, or none for a note
/// or a hint. `line_diagnostic_context` is called at most once
/// per frame, for the active line only, and should return a concise summary
/// from a publication-time index rather than scanning diagnostics.
pub fn show_virtual_text_editor(
    ui: &mut Ui,
    editor_id: egui::Id,
    source: &mut TextSnapshot,
    editable: bool,
    syntax: EditorSyntax,
    requested_line: Option<usize>,
    style: &VirtualEditorStyle<'_>,
    mut layout_line: impl FnMut(&Ui, &LayoutRow<'_>, FontId) -> egui::text::LayoutJob,
    mut line_problem: impl FnMut(usize) -> Option<Problem>,
    mut line_diagnostic_context: impl FnMut(usize) -> Option<String>,
) -> VirtualEditorOutput {
    let session_id = editor_id.with("virtual-session");
    let mut session = ui
        .ctx()
        .data_mut(|data| data.remove_temp::<VirtualEditorSession>(session_id))
        .unwrap_or_default();
    // The owner's text is taken when the owner moves to another one, and
    // kept as the text it holds when it is the editor's own: either is what
    // a refusal of later edits returns to.
    let rebound = session.bound_revision != source.revision();
    let settled = session.settled();
    if (rebound || source.revision() == settled.revision()) && settled.adopt(source) {
        end_composition(ui, &mut session);
        restart_maximum_column_scan(&mut session);
        session.indentation = Indentation::of_lines(
            session
                .model
                .line_slices()
                .map(|line| line.to_string())
                .collect::<Vec<_>>()
                .iter()
                .map(String::as_str),
        );
    }
    session.bound_revision = source.revision();
    session.owner_history = style.owner_history;
    // An editor without the keyboard gets no more of a composition.
    if !ui.memory(|memory| memory.has_focus(editor_id)) {
        end_composition(ui, &mut session);
    }
    let steps_before = session.settled().steps_made();
    if let Some(view) = view::take_queued_view(ui.ctx(), editor_id) {
        end_composition(ui, &mut session);
        view.apply(&mut session, editable);
        restart_maximum_column_scan(&mut session);
    }
    let mut fitted = gutter_fitting(
        style,
        session.model.line_count(),
        monospace_advance(ui, &style.font).max(1.0),
    );
    // A document that cannot be edited sits back on the page's ground
    // rather than in an input's well.
    if !editable {
        fitted.to_mut().background = crate::ui::tokens::Tokens::get(ui.ctx()).color.bg_app;
    }
    let style: &VirtualEditorStyle<'_> = &fitted;
    // Wrapped, the rows are laid out for the width the view had when last
    // drawn, and again for its own width once it knows it.
    let wrap_width = super::editor_font::wraps(ui.ctx()).then(|| {
        wrap::wrap_cells(
            session
                .viewport_size
                .map_or_else(|| ui.available_width(), |size| size.x),
            style.gutter_width + style.code_left_padding,
            RIGHT_PADDING,
            monospace_advance(ui, &style.font).max(1.0),
        )
    });
    session.rows.fit(&session.model, wrap_width);

    if let Some(line) = requested_line {
        end_composition(ui, &mut session);
        let logical_line = line
            .saturating_sub(1)
            .min(session.model.line_count().saturating_sub(1));
        session.model.unfold_at_line(logical_line);
        let index = session.model.char_at_line_column(logical_line, 0);
        session
            .model
            .set_selections(vec![TextSelection::caret(index)]);
        session.maximum_cells = session
            .maximum_cells
            .max(session.model.maximum_selected_line_cells());
    }

    // After source synchronization, so a completion that just spliced text
    // lands its caret on the document the editor now holds.
    let mut reveal = None;
    if let Some(char_index) = take_queued_caret_char_index(ui.ctx(), editor_id) {
        end_composition(ui, &mut session);
        let char_index = char_index.min(session.model.len_chars());
        place_caret(&mut session, char_index);
        reveal = Some(Reveal::Nearest);
    }
    if let Some((line, column)) = take_queued_caret_position(ui.ctx(), editor_id) {
        end_composition(ui, &mut session);
        let logical_line = line
            .saturating_sub(1)
            .min(session.model.line_count().saturating_sub(1));
        let index = session
            .model
            .char_at_line_column(logical_line, column.saturating_sub(1));
        place_caret(&mut session, index);
        reveal = Some(Reveal::CenterIfOutside);
    }

    advance_maximum_column_scan(&mut session);

    let initial_model_revision = session.settled().revision();
    let commanded = take_queued_standard_command(ui.ctx(), editor_id);
    if let Some(command) = commanded {
        end_composition(ui, &mut session);
        handle_standard_command(ui, editor_id, &mut session, command, editable);
        reveal = reveal.or(Some(Reveal::Nearest));
    }
    let mut paste_refused = false;
    match take_browser_paste(ui.ctx(), editor_id) {
        Some(BrowserPaste::Text(text)) if editable => {
            end_composition(ui, &mut session);
            paste(&mut session, &text);
            reveal = reveal.or(Some(Reveal::Nearest));
        }
        Some(BrowserPaste::Refused) => paste_refused = true,
        Some(BrowserPaste::Text(_)) | None => {}
    }
    if let Some(command) = take_queued_structural_command(ui.ctx(), editor_id)
        && (!command.mutates_source() || editable)
    {
        end_composition(ui, &mut session);
        if command == StructuralCommand::MatchBracket {
            session.pairs.go_to_partner(&mut session.model, syntax);
        } else if command == StructuralCommand::ToggleBlockComment {
            block_comment::toggle(&mut session.model, syntax);
        } else {
            apply_model_structural(&mut session.model, syntax, session.indentation, command);
        }
        reveal = reveal.or(Some(Reveal::Nearest));
    }
    if let Some((range, text)) = take_queued_text_replacement(ui.ctx(), editor_id)
        && editable
    {
        end_composition(ui, &mut session);
        replace_text_range(&mut session, range, &text, syntax);
        reveal = reveal.or(Some(Reveal::Nearest));
    }
    if let Some(command) = take_queued_view_command(ui.ctx(), editor_id) {
        end_composition(ui, &mut session);
        handle_view_command(&mut session, syntax, command);
        reveal = reveal.or(Some(Reveal::Nearest));
    }
    if consume_accesskit_text_selection(ui, editor_id, &mut session.model, style) {
        reveal = reveal.or(Some(Reveal::Nearest));
    }
    find_bar::take_open_request(ui.ctx(), editor_id, &mut session, editable);

    // Keys act before the view is laid out, so the frame that moves the
    // caret is the frame that shows it.
    let char_width = monospace_advance(ui, &style.font).max(1.0);
    let tab_moves_focus = tab_moves_focus_mode(ui.ctx());
    let mut input = InputOutcome::default();
    let mut menu_raised = false;
    // While the context menu is open the keys are the menu's: an arrow steps
    // its rows, a letter picks one, and neither reaches the text behind it.
    let menu_open = context_menu_open(ui.ctx(), editor_id);
    if ui.memory(|memory| memory.has_focus(editor_id)) && !menu_open {
        take_zoom_keys(ui.ctx());
        menu_raised = take_menu_keys(ui.ctx(), editor_id);
        if menu_raised {
            reveal = reveal.or(Some(Reveal::Nearest));
        }
        let keys = KeyContext {
            os: ui.ctx().os(),
            editable,
            syntax,
            page_rows: page_rows(&session, ui, style),
            tab_moves_focus,
            now: ui.input(|input| input.time),
        };
        let events = ui.input(|input| input.events.clone());
        // egui moves focus on arrows and Tab before any widget runs, unless
        // the focused widget's lock filter claims them; that filter is only
        // in force from focus's second frame. A key this editor acts on must
        // never also move focus, so a direction egui took from it is undone.
        let claims_tab = editable && !tab_moves_focus;
        if events.iter().any(|event| {
            matches!(
                event,
                egui::Event::Key { key, pressed: true, .. }
                    if matches!(
                        key,
                        Key::ArrowLeft | Key::ArrowRight | Key::ArrowUp | Key::ArrowDown
                    ) || (claims_tab && *key == Key::Tab)
            )
        }) {
            ui.memory_mut(|memory| memory.move_focus(egui::FocusDirection::None));
        }
        for event in events {
            handle_event(ui, &mut session, event, &keys, &mut input);
        }
    }
    if input.toggle_tab_moves_focus {
        set_tab_moves_focus(ui.ctx(), editor_id, !tab_moves_focus);
    }
    if input.caret_moved {
        reveal = reveal.or(Some(Reveal::Nearest));
    }
    // A page moves the view and the caret together, so the caret keeps its
    // place on screen; it is only brought back if the page could not move
    // the view as far as the caret went.
    if input.page_rows != 0 {
        reveal = reveal.map(|_| Reveal::CenterIfOutside);
    }
    if reveal.is_some() || input.page_rows != 0 {
        session.caret_moved_at = ui.input(|input| input.time);
    }
    if input.release_focus {
        ui.memory_mut(|memory| memory.surrender_focus(editor_id));
    }
    if input.escape_used {
        ui.input_mut(|input| input.consume_key(egui::Modifiers::NONE, egui::Key::Escape));
    }
    let tab_moves_focus = tab_moves_focus_mode(ui.ctx());
    let mut caret_anchor = None;
    let mut hover_char_index = None;
    let mut hovered_problem_line = None;
    let mut clicked_problem_line = None;
    let mut requested_scroll = requested_line;
    let available = Vec2::new(ui.available_width(), ui.available_height().max(120.0));
    let layout = egui::Layout::top_down(egui::Align::Min);
    let scroll_output = ui.allocate_ui_with_layout(available, layout, |ui| {
        // The find bar stands over the text, in the space the editor takes;
        // a match it goes to is brought into view in the same frame.
        if session.find.open && find_bar::show(ui, editor_id, &mut session, editable, style) {
            reveal = Some(Reveal::CenterIfOutside);
            session.caret_moved_at = ui.input(|input| input.time);
        }
        session.rows.refresh(&session.model);
        let restored_scroll = session.restore_scroll.take();
        let scroll_offset = planned_scroll_offset(
            ui.ctx(),
            &session,
            style,
            char_width,
            reveal,
            input.page_rows,
        )
        .or(restored_scroll);
        let top_line = view::take_top_line(ui.ctx(), editor_id, &session, style.line_height);
        let scroll_offset = top_line.or(scroll_offset);
        let mut scroll_area = egui::ScrollArea::both()
            .id_salt(editor_id.with("scroll"))
            .auto_shrink([false, false]);
        if let Some(offset) = scroll_offset {
            scroll_area = scroll_area.scroll_offset(offset);
        }
        scroll_area.show_viewport(ui, |ui, viewport| {
            session.viewport_size = Some(viewport.size());
            if session.rows.wraps() {
                let width = wrap::wrap_cells(
                    viewport.width(),
                    style.gutter_width + style.code_left_padding,
                    RIGHT_PADDING,
                    char_width,
                );
                session.rows.fit(&session.model, Some(width));
            }
            let content_size = content_size(&session, style, char_width).max(viewport.size());
            ui.set_min_size(content_size);
            let content_rect = egui::Rect::from_min_size(ui.min_rect().min, content_size);
            ui.painter()
                .rect_filled(content_rect, 0.0, style.background);
            let response = ui
                .interact(content_rect, editor_id, Sense::click_and_drag())
                .on_hover_cursor(egui::CursorIcon::Text);
            response.widget_info(|| {
                egui::WidgetInfo::labeled(
                    egui::WidgetType::TextEdit,
                    ui.is_enabled(),
                    style.accessible_label,
                )
            });
            let pressed = response.is_pointer_button_down_on()
                && ui.input(|input| input.pointer.button_pressed(egui::PointerButton::Primary));
            if response.is_pointer_button_down_on()
                && ui.input(|input| input.pointer.any_pressed())
                && session.ime.is_some()
            {
                end_composition(ui, &mut session);
                session.rows.refresh(&session.model);
            }
            if pressed {
                session
                    .touch
                    .begin_press(ui.input(egui::InputState::any_touches));
            }
            // A mouse press focuses the editor, so a drag that selects
            // leaves the keyboard with the selection; a finger focuses it
            // only with a tap, so scrolling never raises a keyboard.
            // Focus is asked for only when it is elsewhere: asking again
            // would drop the key filter below and interrupt a composition.
            if (response.clicked() || (pressed && !session.touch.is_touch()))
                && !response.has_focus()
            {
                response.request_focus();
            }

            let origin = content_rect.min;
            let first_row = (viewport.top().max(0.0) / style.line_height).floor() as usize;
            let row_count = (viewport.height() / style.line_height).ceil() as usize + 1;
            let code_origin_x = origin.x + style.gutter_width + style.code_left_padding;
            let first_cell = ((viewport.left() + style.gutter_width - code_origin_x).max(0.0)
                / char_width)
                .floor() as usize;
            let cell_count = (viewport.width() / char_width).ceil() as usize + 1;

            let pointer_position = response.interact_pointer_pos();
            let hit = |session: &VirtualEditorSession, pointer| {
                hit_test(
                    &session.model,
                    &session.rows,
                    pointer,
                    origin,
                    viewport,
                    style,
                    char_width,
                )
            };
            // A finger may be about to scroll, so only a mouse or a pen
            // places the caret as it goes down; a tap places it when it
            // lifts. The gutter's fold marks take their own clicks, so a
            // press there leaves the caret alone.
            let gutter_right = origin.x + viewport.left() + style.gutter_width;
            if pressed
                && !session.touch.is_touch()
                && let Some(pointer) = pointer_position
                && pointer.x > gutter_right
            {
                let (line, column) = hit(&session, pointer);
                let modifiers = ui.input(|input| input.modifiers);
                session.drag_anchor = Some((line, column));
                session.column_drag = modifiers.alt && modifiers.shift;
                let index = session.model.char_at_line_column(line, column);
                if modifiers.alt && !modifiers.shift {
                    session.model.add_cursor(index);
                } else if modifiers.shift {
                    let anchor = session
                        .model
                        .selections()
                        .last()
                        .map_or(index, |selection| selection.anchor);
                    session.model.set_selections(vec![TextSelection {
                        anchor,
                        cursor: index,
                    }]);
                } else {
                    session
                        .model
                        .set_selections(vec![TextSelection::caret(index)]);
                }
                session.preferred_column = None;
                session.caret_moved_at = ui.input(|input| input.time);
            }
            if session.touch.is_touch() {
                // One finger dragging scrolls the source under it.
                if response.dragged() {
                    ui.scroll_with_delta_animation(
                        response.drag_delta(),
                        egui::style::ScrollAnimation::none(),
                    );
                }
                if response.clicked()
                    && let Some(pointer) = pointer_position
                {
                    let (line, column) = hit(&session, pointer);
                    let index = session.model.char_at_line_column(line, column);
                    session
                        .model
                        .set_selections(vec![TextSelection::caret(index)]);
                    session.preferred_column = None;
                    session.touch.show_handles(false);
                }
            }
            if response.double_clicked()
                && let Some(pointer) = pointer_position
            {
                let (line, column) = hit(&session, pointer);
                let index = session.model.char_at_line_column(line, column);
                select_word_at(&mut session.model, index);
                session.drag_anchor = None;
                session.preferred_column = None;
                session.touch.show_handles(session.touch.is_touch());
            }
            // A third click selects its whole line, with the line's break.
            if response.triple_clicked()
                && let Some(pointer) = pointer_position
            {
                let (line, _) = hit(&session, pointer);
                select_line_at(&mut session.model, line);
                session.drag_anchor = None;
                session.preferred_column = None;
            }
            if response.dragged()
                && !session.touch.is_touch()
                && let Some(pointer) = pointer_position
                && let Some((anchor_line, anchor_column)) = session.drag_anchor
            {
                let (line, column) = hit_test(
                    &session.model,
                    &session.rows,
                    pointer,
                    origin,
                    viewport,
                    style,
                    char_width,
                );
                if session.column_drag {
                    let anchor_cell = session.model.cell_at(anchor_line, anchor_column) as f32;
                    let cell = hit_cell(pointer, origin, viewport, style, char_width);
                    session
                        .model
                        .set_column_selection(anchor_line, anchor_cell, line, cell);
                } else {
                    session.model.set_selections(vec![TextSelection {
                        anchor: session
                            .model
                            .char_at_line_column(anchor_line, anchor_column),
                        cursor: session.model.char_at_line_column(line, column),
                    }]);
                }
                // Held past the top or the bottom of the view, the drag
                // scrolls the source toward the pointer, faster the further
                // past it is, so the selection reaches lines out of view.
                let view = ui.clip_rect();
                let past = (pointer.y - view.bottom()).max(0.0) - (view.top() - pointer.y).max(0.0);
                if past != 0.0 {
                    let speed = (past.abs() + style.line_height) * DRAG_SCROLL_RATE;
                    let step = speed * ui.input(|input| input.stable_dt.min(0.1));
                    ui.scroll_with_delta_animation(
                        Vec2::new(0.0, -step.copysign(past)),
                        egui::style::ScrollAnimation::none(),
                    );
                    ui.ctx().request_repaint();
                }
            }
            if response.drag_stopped() {
                session.drag_anchor = None;
                session.column_drag = false;
            }
            // A right-click (or a long press) opens the context menu on
            // what it points at: outside the selection it first moves the
            // caret there, inside it keeps the selection the menu acts on.
            // A long press selects the word under the finger, with the
            // handles that adjust it.
            let long_touched = response.long_touched();
            if (response.secondary_clicked() || long_touched)
                && let Some(pointer) = ui.input(|input| input.pointer.interact_pos())
            {
                let (line, column) = hit(&session, pointer);
                let index = session.model.char_at_line_column(line, column);
                let inside_selection = session.model.selections().iter().any(|selection| {
                    let range = selection.range();
                    range.start < range.end && range.start <= index && index <= range.end
                });
                if !inside_selection {
                    if long_touched {
                        select_word_at(&mut session.model, index);
                    } else {
                        session
                            .model
                            .set_selections(vec![TextSelection::caret(index)]);
                    }
                    session.preferred_column = None;
                }
                session.touch.show_handles(long_touched);
                if !response.has_focus() {
                    response.request_focus();
                }
            }
            if let Some(selection) = touch::drag_selection_handles(
                ui,
                editor_id,
                &mut session,
                response.has_focus(),
                origin,
                viewport,
                style,
                char_width,
            ) {
                session.model.set_selections(vec![selection]);
                session.preferred_column = None;
            }

            let wrapped = session.rows.wraps();
            let viewport_lines = if wrapped {
                let end =
                    (first_row + row_count + ROW_OVERSCAN).min(session.rows.count(&session.model));
                (first_row.saturating_sub(ROW_OVERSCAN)..end)
                    .filter_map(|row| {
                        let span = session.rows.span(&session.model, row)?;
                        let line =
                            session
                                .model
                                .wrapped_row(row, span.line, span.columns.clone())?;
                        Some((line, span))
                    })
                    .collect::<Vec<_>>()
            } else {
                session
                    .model
                    .viewport(
                        first_row,
                        row_count,
                        first_cell,
                        cell_count,
                        ROW_OVERSCAN,
                        COLUMN_OVERSCAN,
                    )
                    .into_iter()
                    .map(|line| {
                        let span = wrap::RowSpan {
                            line: line.logical_line,
                            columns: 0..usize::MAX,
                            first: true,
                            last: true,
                        };
                        (line, span)
                    })
                    .collect()
            };
            let sticky_gutter_left = origin.x + viewport.left();
            let sticky_separator = sticky_gutter_left + style.gutter_width;
            let lanes = GutterLanes::of(
                style,
                line_number_width(session.model.line_count(), char_width),
            );
            let code_clip = ui.clip_rect().intersect(egui::Rect::from_min_max(
                egui::pos2(sticky_separator + 1.0, ui.clip_rect().top()),
                ui.clip_rect().right_bottom(),
            ));
            let code_painter = ui.painter().with_clip_rect(code_clip);
            // Marks of findings made before the latest edits are dimmed.
            let mut mark_painter = code_painter.clone();
            let mut gutter_mark_painter = ui.painter().clone();
            if style.marks_outdated {
                mark_painter.multiply_opacity(OUTDATED_MARK_OPACITY);
                gutter_mark_painter.multiply_opacity(OUTDATED_MARK_OPACITY);
            }
            let gutter_rect = egui::Rect::from_min_max(
                egui::pos2(sticky_gutter_left, ui.clip_rect().top()),
                egui::pos2(sticky_separator, ui.clip_rect().bottom()),
            );
            ui.painter().rect_filled(gutter_rect, 0.0, style.background);
            ui.painter().vline(
                sticky_separator,
                gutter_rect.y_range(),
                Stroke::new(1.0, style.border),
            );

            let pointer_hover = ui.input(|input| input.pointer.hover_pos());
            if let Some(pointer) = pointer_hover
                .filter(|pointer| ui.clip_rect().contains(*pointer) && pointer.x > sticky_separator)
            {
                let (line, column) = hit_test(
                    &session.model,
                    &session.rows,
                    pointer,
                    origin,
                    viewport,
                    style,
                    char_width,
                );
                hover_char_index = Some(session.model.char_at_line_column(line, column));
            }
            // A line that starts a region shows its fold control while the
            // pointer is over its row of the gutter; a click there folds it.
            let fold_hover = pointer_hover
                .filter(|pointer| {
                    response.hovered()
                        && ui.clip_rect().contains(*pointer)
                        && pointer.x <= sticky_separator
                })
                .map(|pointer| {
                    hit_test(
                        &session.model,
                        &session.rows,
                        pointer,
                        origin,
                        viewport,
                        style,
                        char_width,
                    )
                    .0
                })
                .filter(|&line| {
                    !session
                        .model
                        .folds()
                        .iter()
                        .any(|fold| fold.start_line == line)
                        && fold_region_at(&mut session, syntax, line).is_some()
                });
            // The bracket or block word at the caret and its other end, each
            // boxed, as long as the caret stays there.
            let pair = session.pairs.at_caret(&session.model, syntax).cloned();
            // Each folded line's mark after its text, kept for a click.
            let mut fold_marks = Vec::new();
            for (line, span) in viewport_lines {
                let row_top = origin.y + line.visible_row as f32 * style.line_height;
                let row_rect = egui::Rect::from_min_size(
                    egui::pos2(origin.x + viewport.left(), row_top),
                    Vec2::new(viewport.width(), style.line_height),
                );
                if !row_rect.intersects(ui.clip_rect()) {
                    continue;
                }
                // A wrapped row draws its stretch of the line from the
                // code's edge, clipped to that stretch.
                let (row_origin_x, row_painter, row_mark_painter) = if wrapped {
                    let row_origin_x = code_origin_x - line.first_cell as f32 * char_width;
                    let left = if span.first {
                        code_clip.left()
                    } else {
                        code_origin_x
                    };
                    let right = if span.last {
                        code_clip.right()
                    } else {
                        row_origin_x
                            + session.model.cell_at(line.logical_line, span.columns.end) as f32
                                * char_width
                    };
                    let clip = code_clip.intersect(egui::Rect::from_x_y_ranges(
                        left..=right.max(left),
                        code_clip.y_range(),
                    ));
                    (
                        row_origin_x,
                        code_painter.with_clip_rect(clip),
                        mark_painter.with_clip_rect(clip),
                    )
                } else {
                    (code_origin_x, code_painter.clone(), mark_painter.clone())
                };
                let one_based_line = line.logical_line + 1;
                let is_active = session.model.selections().iter().any(|selection| {
                    session.model.line_column_for_char(selection.cursor).0 == line.logical_line
                });
                // The cross-probed line is where the reader is, so it takes
                // the active-item accent.
                let row_fill = if style.cross_probe_line == Some(line.logical_line) {
                    Some(style.accent.linear_multiply(0.08))
                } else if is_active {
                    Some(style.active_background)
                } else if pointer_hover.is_some_and(|pointer| row_rect.contains(pointer)) {
                    Some(style.hover_background)
                } else {
                    None
                };
                if let Some(fill) = row_fill {
                    code_painter.rect_filled(row_rect, 0.0, fill);
                }

                paint_selections(
                    &row_painter,
                    &session.model,
                    line.logical_line,
                    row_rect,
                    row_origin_x,
                    char_width,
                    style.selection_background,
                );
                paint_occurrences(
                    &row_painter,
                    &session.model,
                    style,
                    line.logical_line,
                    row_rect,
                    row_origin_x,
                    char_width,
                );
                if let Some(pair) = pair.as_ref() {
                    paint_pair(
                        &row_painter,
                        &session.model,
                        style,
                        pair,
                        line.logical_line,
                        row_rect,
                        row_origin_x,
                        char_width,
                    );
                }
                find_bar::paint_matches(
                    &row_painter,
                    &session.model,
                    &session.find,
                    line.logical_line,
                    row_rect,
                    row_origin_x,
                    char_width,
                    style,
                );
                // Thin rules down the indentation, one at each indent stop
                // the line reaches, so a nested block's depth reads at a
                // glance.
                if span.first {
                    let unit = session.indentation.cells();
                    let guide = Stroke::new(1.0, style.border);
                    for stop in 0..indent_depth(&session.model, line.logical_line, unit) {
                        let x = row_painter.round_to_pixel_center(
                            row_origin_x + (stop * unit) as f32 * char_width,
                        );
                        row_painter.vline(x, row_rect.y_range(), guide);
                    }
                }
                let job = layout_line(
                    ui,
                    &LayoutRow {
                        text: &line.text,
                        logical_line: line.logical_line,
                        first_column: line.first_column,
                        document: &session.model,
                    },
                    style.font.clone(),
                );
                let galley = ui.fonts_mut(|fonts| {
                    let job = cells::fit(job, line.first_cell, char_width, |font, character| {
                        fonts.glyph_width(font, character)
                    });
                    fonts.layout_job(job)
                });
                row_painter.galley(
                    egui::pos2(
                        row_origin_x + line.first_cell as f32 * char_width,
                        row_top + (style.line_height - galley.size().y) * 0.5,
                    ),
                    galley,
                    style.text,
                );
                // A folded line ends in a mark that stands for the lines it
                // hides, after its text; a click there opens them.
                if line.folded_line_count > 0 && span.last {
                    let left = row_origin_x
                        + session.model.cell_at(line.logical_line, line.total_columns) as f32
                            * char_width
                        + char_width;
                    let mark = egui::Rect::from_min_size(
                        egui::pos2(left, row_rect.top() + 3.0),
                        Vec2::new(
                            (2.5 * char_width).round(),
                            (style.line_height - 6.0).max(4.0),
                        ),
                    );
                    paint_fold_mark(&row_painter, mark, style);
                    fold_marks.push((mark, line.logical_line));
                }
                // A line that runs on past an edge of the view fades into it
                // there, so a clipped line reads as one that goes on.
                let line_right = code_origin_x
                    + session.model.cell_at(line.logical_line, line.total_columns) as f32
                        * char_width;
                let shown_row = row_rect.intersect(code_clip);
                let row_color =
                    row_fill.map_or(style.background, |fill| style.background.blend(fill));
                if !wrapped && line_right > code_clip.right() + 0.5 {
                    paint_edge_fade(&code_painter, shown_row, true, row_color);
                }
                if !wrapped && line.total_columns > 0 && code_clip.left() > code_origin_x + 0.5 {
                    paint_edge_fade(&code_painter, shown_row, false, row_color);
                }
                let first_mark = style
                    .marks
                    .partition_point(|mark| mark.line < line.logical_line);
                let line_marks = style.marks[first_mark..]
                    .iter()
                    .take_while(|mark| mark.line == line.logical_line);
                for mark in line_marks {
                    paint_source_mark(
                        &row_mark_painter,
                        &session.model,
                        mark,
                        row_origin_x,
                        row_top + style.line_height - 2.5,
                        char_width,
                        style,
                    );
                }

                // The line number is neutral. A warning or an error on
                // the line is a mark in its own lane left of the number; an
                // edited line is a change bar at the gutter's edge; a
                // folded line's mark is in the lane at the code's edge.
                // A line's number and its problem stand beside its first
                // row; an edit's bar runs beside all of them.
                let problem = if span.first {
                    line_problem(line.logical_line)
                } else {
                    None
                };
                let number_color = if is_active {
                    style.text_dim
                } else {
                    style.text_faint
                };
                if span.first {
                    ui.painter().text(
                        egui::pos2(sticky_gutter_left + lanes.number_right, row_rect.center().y),
                        egui::Align2::RIGHT_CENTER,
                        one_based_line.to_string(),
                        style.font.clone(),
                        number_color,
                    );
                }
                if let Some(problem) = problem {
                    let center =
                        egui::pos2(sticky_gutter_left + lanes.mark_center, row_rect.center().y);
                    paint_problem_mark(
                        &gutter_mark_painter,
                        egui::Rect::from_center_size(center, Vec2::splat(lanes.mark_side)),
                        problem,
                    );
                    // The mark's lane, a row tall, is what the pointer
                    // finds it by.
                    let lane = egui::Rect::from_center_size(
                        center,
                        Vec2::new(GutterLanes::lane(style), style.line_height),
                    );
                    if response.hovered()
                        && pointer_hover.is_some_and(|pointer| {
                            lane.contains(pointer) && ui.clip_rect().contains(pointer)
                        })
                    {
                        hovered_problem_line = Some(line.logical_line);
                        ui.ctx().set_cursor_icon(egui::CursorIcon::PointingHand);
                    }
                }
                if style.edited_lines.contains(&line.logical_line) {
                    ui.painter().rect_filled(
                        egui::Rect::from_min_max(
                            egui::pos2(sticky_separator - 1.0 - CHANGE_BAR_WIDTH, row_top),
                            egui::pos2(sticky_separator - 1.0, row_top + style.line_height),
                        ),
                        0.0,
                        style.accent,
                    );
                }
                // A box with a plus: the lines it holds open on a click. A
                // box with a minus, while the pointer is over the gutter
                // beside it: the region the line starts folds on one.
                let folded = line.folded_line_count > 0;
                if folded || (span.first && fold_hover == Some(line.logical_line)) {
                    let marker = egui::Rect::from_center_size(
                        egui::pos2(sticky_gutter_left + lanes.fold_center, row_rect.center().y),
                        Vec2::splat(lanes.mark_side + 1.0),
                    );
                    let ink = Stroke::new(1.0, style.text_dim);
                    ui.painter()
                        .rect_stroke(marker, 1.0, ink, egui::StrokeKind::Inside);
                    ui.painter().hline(
                        (marker.left() + 2.0)..=(marker.right() - 2.0),
                        marker.center().y,
                        ink,
                    );
                    if folded {
                        ui.painter().vline(
                            marker.center().x,
                            (marker.top() + 2.0)..=(marker.bottom() - 2.0),
                            ink,
                        );
                    }
                }
            }

            if let Some(pointer) = pointer_hover
                && response.hovered()
                && fold_marks.iter().any(|(mark, _)| mark.contains(pointer))
            {
                ui.ctx().set_cursor_icon(egui::CursorIcon::PointingHand);
            }
            if response.clicked_by(egui::PointerButton::Primary)
                && let Some(pointer) = response.interact_pointer_pos()
                && let Some((_, line)) = fold_marks.iter().find(|(mark, _)| mark.contains(pointer))
            {
                session.model.unfold_at_line(*line);
            }
            // A finding's mark takes the caret to the finding on a click. A
            // folded line opens on a click anywhere else in its row of the
            // gutter, a row tall and the gutter wide whatever the text size;
            // a line that starts a region folds it on one.
            if response.clicked_by(egui::PointerButton::Primary)
                && let Some(pointer) = response.interact_pointer_pos()
                && pointer.x <= sticky_separator
            {
                let (line, _) = hit_test(
                    &session.model,
                    &session.rows,
                    pointer,
                    origin,
                    viewport,
                    style,
                    char_width,
                );
                let on_mark = (pointer.x - (sticky_gutter_left + lanes.mark_center)).abs()
                    <= GutterLanes::lane(style) * 0.5;
                if on_mark && line_problem(line).is_some() {
                    clicked_problem_line = Some(line);
                } else if !session.model.unfold_at_line(line)
                    && let Some((start, end)) = fold_region_at(&mut session, syntax, line)
                {
                    session.model.fold_lines(start, end);
                }
            }

            caret_anchor = primary_caret_anchor(&session, origin, code_origin_x, char_width, style);
            let focused = response.has_focus();
            paint_carets_and_ime(
                ui,
                &session,
                focused,
                editable,
                origin,
                code_origin_x,
                char_width,
                style,
            );
            touch::paint_selection_handles(
                &code_painter,
                &session,
                focused,
                origin,
                style,
                char_width,
            );
            if focused && tab_moves_focus {
                paint_tab_moves_focus_badge(ui, viewport, origin, style);
            }

            if let Some(line) = requested_scroll.take() {
                let logical_line = line
                    .saturating_sub(1)
                    .min(session.model.line_count().saturating_sub(1));
                if let Some((visible_row, _)) = session.rows.row_of(&session.model, logical_line, 0)
                {
                    // The line's start, where the caret is put: centred
                    // down the view, and the view back at the first column.
                    // The whole line's width centred would scroll a
                    // narrow view sideways off the caret.
                    let rect = egui::Rect::from_min_size(
                        egui::pos2(origin.x, origin.y + visible_row as f32 * style.line_height),
                        Vec2::new(char_width, style.line_height),
                    );
                    ui.scroll_to_rect(rect, Some(egui::Align::Center));
                }
            }
            // The editor takes focus on every press, so a press never
            // frames it: only focus that Tab moved here shows the ring,
            // and the caret says where typing goes the rest of the time.
            // Painted last, over the code, and around the visible part of
            // a document that scrolls past its viewport.
            if crate::ui::theme::focus_is_visible(ui.ctx(), &response) {
                crate::ui::theme::paint_focus_ring(
                    ui,
                    &response,
                    ui.clip_rect().intersect(content_rect),
                );
            }
            response
        })
    });
    session.scroll_id = Some(scroll_output.inner.id);
    find_bar::paint_ticks(
        ui.painter(),
        &session,
        scroll_output.inner.inner_rect,
        style,
    );
    let response = scroll_output.inner.inner;
    // A menu's command leaves the keyboard with the editor it acted on, so
    // the next key, a Ctrl+V after a refused Paste included, reaches it.
    // Asked once the editor has taken this pass's pointer: asked before, the
    // click on the menu row that chose the command takes it away again.
    // Asking again while focused would drop the key filter and interrupt a
    // composition.
    if commanded.is_some() && !response.has_focus() {
        response.request_focus();
    }
    if response.has_focus() {
        claim_editing_keys(ui, editor_id, editable && !tab_moves_focus);
        rspice_ui_kit::input::claim_command_keys(
            ui.ctx(),
            editor_id,
            rspice_ui_kit::input::CommandKeys::All,
        );
        announce_tab_mode_change(ui, editor_id, &response, tab_moves_focus, style);
    }
    let settled = session.settled();
    let changed = settled.revision() != initial_model_revision;
    let joins_last_step = changed && settled.steps_made() == steps_before;
    if changed {
        *source = settled.snapshot();
        session.bound_revision = source.revision();
        session.maximum_cells = session
            .maximum_cells
            .max(session.model.maximum_selected_line_cells());
        restart_maximum_column_scan(&mut session);
    }
    // The caret is told as the text is, without a composition.
    let settled = session.settled();
    let (cursor_line, cursor_column) = settled.selections().last().map_or((0, 0), |selection| {
        settled.line_column_for_char(selection.cursor)
    });
    publish_caret_line(ui.ctx(), editor_id, cursor_line);
    let cursor_char_index = settled
        .selections()
        .last()
        .map_or(0, |selection| selection.cursor);
    let selected_char_range = settled.selections().last().and_then(|selection| {
        let range = selection.range();
        (range.start != range.end).then_some((range.start, range.end))
    });
    crate::workbench::text_editor::text_editor_commands::publish_caret_place(
        ui.ctx(),
        editor_id,
        crate::workbench::text_editor::text_editor_commands::CaretPlace {
            line: cursor_line,
            column: cursor_column,
            selected: selected_char_range.map_or(0, |(start, end)| end.abs_diff(start)),
        },
    );
    update_accesskit_text_state(
        ui,
        editor_id,
        &response,
        &session.model,
        &session.rows,
        editable,
        tab_moves_focus,
        style,
        &mut line_diagnostic_context,
    );
    // A page reads whether the menu may show by this id before it draws.
    debug_assert_eq!(
        egui::Popup::default_response_id(&response),
        context_menu_id(editor_id)
    );
    if menu_raised {
        crate::ui::widgets::raise_context_menu(
            &response,
            caret_anchor.unwrap_or_else(|| response.rect.left_top()),
        );
    }
    let unanswered_history = session.unanswered_history.take();
    let scrolled = scroll_output.inner.state.offset;
    view::keep_shown_lines(ui.ctx(), editor_id, &session, scrolled.y, style.line_height);
    let view = EditorView::of(&session, scrolled);
    crate::workbench::text_editor::text_editor_commands::publish_history_steps(
        ui.ctx(),
        editor_id,
        &session.model,
    );
    let find_in_files = session.find.take_files_request();
    ui.ctx()
        .data_mut(|data| data.insert_temp(session_id, session));
    VirtualEditorOutput {
        changed,
        joins_last_step,
        cursor_line,
        cursor_column,
        cursor_char_index,
        hover_char_index,
        selected_char_range,
        unanswered_history,
        paste_refused,
        caret_anchor,
        view,
        hovered_problem_line,
        clicked_problem_line,
        refused_edit: input.refused_edit,
        find_in_files,
        response,
    }
}

/// Where a popover should sit so it points at the primary caret.
///
/// This repeats the caret's own geometry deliberately: the painter skips the
/// caret on half of every blink cycle, and a popover that moved with the blink
/// would be unusable. `None` means the caret's line is folded or scrolled out
/// of the viewport, which is the one case where there is no honest position to
/// offer.
fn primary_caret_anchor(
    session: &VirtualEditorSession,
    origin: egui::Pos2,
    code_origin_x: f32,
    char_width: f32,
    style: &VirtualEditorStyle<'_>,
) -> Option<egui::Pos2> {
    let cursor = session.model.selections().last()?.cursor;
    let (visible_row, cell) = row_cell_for_char(session, cursor)?;
    Some(egui::pos2(
        code_origin_x + cell as f32 * char_width,
        origin.y + (visible_row + 1) as f32 * style.line_height + 4.0,
    ))
}

/// Where `char_index` is drawn: its row, and the display cell it starts at
/// along that row. `None` while its line is folded away.
fn row_cell_for_char(session: &VirtualEditorSession, char_index: usize) -> Option<(usize, usize)> {
    let (line, column) = session.model.line_column_for_char(char_index);
    let (row, start) = session.rows.row_of(&session.model, line, column)?;
    let start_cell = if start == 0 {
        0
    } else {
        session.model.cell_at(line, start)
    };
    Some((row, session.model.cell_at(line, column) - start_cell))
}

/// Replace characters `range` with `text` as one undoable edit, the caret
/// after it. A closing word put in this way takes its line back as a typed
/// one does.
fn replace_text_range(
    session: &mut VirtualEditorSession,
    range: Range<usize>,
    text: &str,
    syntax: EditorSyntax,
) {
    let length = session.model.len_chars();
    session.model.set_selections(vec![TextSelection {
        anchor: range.start.min(length),
        cursor: range.end.min(length),
    }]);
    grow_maximum_cells_for_insertion(session, text);
    session.model.insert_at_selections(text);
    if syntax == EditorSyntax::VerilogA {
        dedent_closing_word_at_caret(&mut session.model);
    }
    session.preferred_column = None;
}

/// Put a single caret at `char_index`, unfolding its line.
fn place_caret(session: &mut VirtualEditorSession, char_index: usize) {
    let (line, _) = session.model.line_column_for_char(char_index);
    session.model.unfold_at_line(line);
    session
        .model
        .set_selections(vec![TextSelection::caret(char_index)]);
    session.preferred_column = None;
    session.maximum_cells = session
        .maximum_cells
        .max(session.model.maximum_selected_line_cells());
}

/// Select `line` whole, from its start to the next line's, so a cut or a
/// copy takes the line with its break; the last line runs to the end.
fn select_line_at(model: &mut TextDocumentModel, line: usize) {
    let start = model.char_at_line_column(line, 0);
    let end = if line + 1 < model.line_count() {
        model.char_at_line_column(line + 1, 0)
    } else {
        model.len_chars()
    };
    model.set_selections(vec![TextSelection {
        anchor: start,
        cursor: end,
    }]);
}

/// How many indent stops `unit` cells apart the leading spaces and tabs
/// of `line` reach.
fn indent_depth(model: &TextDocumentModel, line: usize, unit: usize) -> usize {
    let Some(content) = model.line_content_char_range(line) else {
        return 0;
    };
    let indented = content
        .take_while(|&index| matches!(model.char_at(index), Some(' ' | '\t')))
        .count();
    model.cell_at(line, indented) / unit
}

/// The widest region `line` starts that folds at least one line away, from
/// the regions found for the text the model holds: they are found again
/// only once the text or its syntax has changed.
fn fold_region_at(
    session: &mut VirtualEditorSession,
    syntax: EditorSyntax,
    line: usize,
) -> Option<(usize, usize)> {
    let revision = session.model.revision();
    let stale = session
        .fold_regions
        .as_ref()
        .is_none_or(|kept| kept.revision != revision || kept.syntax != syntax);
    if stale {
        session.fold_regions = Some(FoldRegions {
            revision,
            syntax,
            regions: discover_fold_regions(&session.model, syntax),
        });
    }
    session
        .fold_regions
        .as_ref()?
        .regions
        .iter()
        .filter(|(start, end)| *start == line && *end > start + 1)
        .max_by_key(|(_, end)| *end)
        .copied()
}

/// Select the word at `char_index`, or the single character there when it
/// is not part of a word. A line break is never selected.
fn select_word_at(model: &mut TextDocumentModel, char_index: usize) {
    let length = model.len_chars();
    let is_word = |index: usize| model.char_at(index).is_some_and(is_word_character);
    let range = if is_word(char_index) || (char_index > 0 && is_word(char_index - 1)) {
        let mut start = char_index;
        while start > 0 && is_word(start - 1) {
            start -= 1;
        }
        let mut end = char_index;
        while end < length && is_word(end) {
            end += 1;
        }
        start..end
    } else if model
        .char_at(char_index)
        .is_some_and(|character| !matches!(character, '\r' | '\n'))
    {
        char_index..char_index + 1
    } else {
        char_index..char_index
    };
    model.set_selections(vec![TextSelection {
        anchor: range.start,
        cursor: range.end,
    }]);
}

/// Rows one PageUp or PageDown moves: the whole rows the viewport shows.
fn page_rows(session: &VirtualEditorSession, ui: &Ui, style: &VirtualEditorStyle<'_>) -> usize {
    let height = session
        .viewport_size
        .map_or_else(|| ui.available_height(), |size| size.y);
    (height.max(0.0) / style.line_height).floor() as usize
}

fn content_size(
    session: &VirtualEditorSession,
    style: &VirtualEditorStyle<'_>,
    char_width: f32,
) -> Vec2 {
    let rows = session.rows.count(&session.model).max(1);
    // Wrapped, the text is as wide as the view, so it never scrolls sideways.
    let width = if session.rows.wraps() {
        0.0
    } else {
        style.gutter_width
            + style.code_left_padding
            + session.maximum_cells as f32 * char_width
            + RIGHT_PADDING
    };
    Vec2::new(width, rows as f32 * style.line_height + BOTTOM_PADDING)
}

/// The primary caret's cell in content coordinates, or `None` when its line
/// is folded away.
fn caret_content_rect(
    session: &VirtualEditorSession,
    style: &VirtualEditorStyle<'_>,
    char_width: f32,
) -> Option<egui::Rect> {
    let cursor = session.model.selections().last()?.cursor;
    let (row, cell) = row_cell_for_char(session, cursor)?;
    Some(egui::Rect::from_min_size(
        egui::pos2(
            style.gutter_width + style.code_left_padding + cell as f32 * char_width,
            row as f32 * style.line_height,
        ),
        Vec2::new(char_width, style.line_height),
    ))
}

/// The scroll offset this frame should start from, when a key or a command
/// moved the caret or paged the view. `None` leaves the scroll area where it
/// was. The offset is set before the view is laid out, so the caret is never
/// drawn outside it.
fn planned_scroll_offset(
    ctx: &egui::Context,
    session: &VirtualEditorSession,
    style: &VirtualEditorStyle<'_>,
    char_width: f32,
    reveal: Option<Reveal>,
    page_rows: isize,
) -> Option<Vec2> {
    if reveal.is_none() && page_rows == 0 {
        return None;
    }
    let viewport = session.viewport_size?;
    let mut offset = egui::scroll_area::State::load(ctx, session.scroll_id?)?.offset;
    offset.y += page_rows as f32 * style.line_height;
    if let Some(reveal) = reveal
        && let Some(caret) = caret_content_rect(session, style, char_width)
    {
        offset = revealed_offset(offset, viewport, caret, style, char_width, reveal);
    }
    let maximum = (content_size(session, style, char_width) - viewport).max(Vec2::ZERO);
    Some(offset.clamp(Vec2::ZERO, maximum))
}

/// `offset` moved as little as brings `caret` a margin inside the viewport,
/// or centred on it for [`Reveal::CenterIfOutside`]. The sticky gutter hides
/// the viewport's left edge, so the code's visible span starts after it.
fn revealed_offset(
    mut offset: Vec2,
    viewport: Vec2,
    caret: egui::Rect,
    style: &VirtualEditorStyle<'_>,
    char_width: f32,
    reveal: Reveal,
) -> Vec2 {
    let code_left = style.gutter_width + style.code_left_padding;
    let code_width = (viewport.x - code_left).max(char_width);
    let margin_x = (REVEAL_MARGIN_COLUMNS * char_width).min(code_width * 0.25);
    let margin_y = (REVEAL_MARGIN_ROWS * style.line_height)
        .min(((viewport.y - style.line_height) * 0.5).max(0.0));
    let outside_vertically = caret.top() < offset.y || caret.bottom() > offset.y + viewport.y;
    match reveal {
        Reveal::CenterIfOutside if outside_vertically => {
            offset.y = caret.center().y - viewport.y * 0.5;
        }
        Reveal::CenterIfOutside => {}
        Reveal::Nearest => {
            if caret.top() - margin_y < offset.y {
                offset.y = caret.top() - margin_y;
            } else if caret.bottom() + margin_y > offset.y + viewport.y {
                offset.y = caret.bottom() + margin_y - viewport.y;
            }
        }
    }
    if caret.left() - margin_x < offset.x + code_left {
        offset.x = caret.left() - margin_x - code_left;
    } else if caret.right() + margin_x > offset.x + viewport.x {
        offset.x = caret.right() + margin_x - viewport.x;
    }
    offset
}

/// Claim the keys this editor acts on from egui's focus navigation for the
/// next frame: arrows and Escape always, and Tab while it indents.
fn claim_editing_keys(ui: &Ui, editor_id: egui::Id, claim_tab: bool) {
    ui.memory_mut(|memory| {
        memory.set_focus_lock_filter(
            editor_id,
            egui::EventFilter {
                tab: claim_tab,
                horizontal_arrows: true,
                vertical_arrows: true,
                escape: true,
            },
        );
    });
}

/// Whether Tab moves focus out of source editors instead of indenting. One
/// switch for every editor in the window, as a reader who turns it on to
/// leave one expects the next one to let them leave too.
fn tab_moves_focus_mode(ctx: &egui::Context) -> bool {
    ctx.data(|data| data.get_temp::<bool>(egui::Id::new(TAB_MOVES_FOCUS_ID)))
        .unwrap_or(false)
}

const TAB_MOVES_FOCUS_ID: &str = "source-editor-tab-moves-focus";

fn set_tab_moves_focus(ctx: &egui::Context, editor_id: egui::Id, enabled: bool) {
    let now = ctx.input(|input| input.time);
    ctx.data_mut(|data| {
        data.insert_temp(egui::Id::new(TAB_MOVES_FOCUS_ID), enabled);
        data.insert_temp(editor_id.with("tab-mode-announced-at"), now);
    });
}

/// Read the new Tab mode out once it changes, without taking focus: a live
/// status the editor keeps for a few seconds after the switch.
fn announce_tab_mode_change(
    ui: &Ui,
    editor_id: egui::Id,
    response: &Response,
    tab_moves_focus: bool,
    style: &VirtualEditorStyle<'_>,
) {
    let Some(announced_at) = ui
        .ctx()
        .data(|data| data.get_temp::<f64>(editor_id.with("tab-mode-announced-at")))
    else {
        return;
    };
    if ui.input(|input| input.time) - announced_at > TAB_MODE_ANNOUNCEMENT_SECONDS {
        return;
    }
    let status = ui.interact(
        egui::Rect::from_min_size(response.rect.min, Vec2::splat(1.0)),
        editor_id.with("tab-mode-status"),
        Sense::hover(),
    );
    let text = tab_mode_sentence(style, ui.ctx().os(), tab_moves_focus);
    ui.ctx().accesskit_node_builder(status.id, |node| {
        node.set_role(egui::accesskit::Role::Status);
        node.set_live(egui::accesskit::Live::Polite);
        node.set_label(text);
    });
}

/// What Tab does in source editors now, and the chord that switches it.
fn tab_mode_sentence(
    style: &VirtualEditorStyle<'_>,
    os: egui::os::OperatingSystem,
    tab_moves_focus: bool,
) -> String {
    style.messages.format(
        if tab_moves_focus {
            crate::workbench::localization::MessageId::EditorAccessibleTabMovesFocus
        } else {
            crate::workbench::localization::MessageId::EditorAccessibleTabIndents
        },
        &[("shortcut", keymap::tab_moves_focus_chord(os))],
    )
}

fn restart_maximum_column_scan(session: &mut VirtualEditorSession) {
    session.maximum_column_scan = Some(MaximumColumnScan {
        model_revision: session.model.revision(),
        next_line: 0,
        maximum_cells: 0,
    });
}

fn advance_maximum_column_scan(session: &mut VirtualEditorSession) {
    if session
        .maximum_column_scan
        .is_some_and(|scan| scan.model_revision != session.model.revision())
    {
        restart_maximum_column_scan(session);
    }
    let Some(scan) = &mut session.maximum_column_scan else {
        return;
    };
    let line_count = session.model.line_count();
    let scanned = (line_count - scan.next_line).min(MAXIMUM_COLUMN_SCAN_LINES_PER_FRAME);
    scan.maximum_cells = scan.maximum_cells.max(
        session
            .model
            .maximum_line_cells_in_range(scan.next_line, scanned),
    );
    scan.next_line += scanned;
    session.maximum_cells = session.maximum_cells.max(scan.maximum_cells);
    if scan.next_line >= line_count {
        session.maximum_cells = scan.maximum_cells;
        session.maximum_column_scan = None;
    }
}

/// Where the gutter's parts sit, as distances from its left edge: a
/// problem's mark centred in the room left of the widest line number, so a
/// gutter wider than its parts need keeps the mark in the middle of its room
/// rather than against the edge; the number, right-aligned; and a folded
/// line's mark in a lane at the code's edge. Each lane is at least as wide as
/// a mark of the text's size and its room.
#[derive(Clone, Copy, Debug)]
struct GutterLanes {
    mark_side: f32,
    mark_center: f32,
    number_right: f32,
    fold_center: f32,
}

impl GutterLanes {
    fn lane(style: &VirtualEditorStyle<'_>) -> f32 {
        Self::mark_side(style) + 2.0 * GUTTER_LANE_PADDING
    }

    fn mark_side(style: &VirtualEditorStyle<'_>) -> f32 {
        (GUTTER_MARK_SIDE * style.line_height / GUTTER_MARK_ROW).round()
    }

    /// The lanes of `style`'s gutter beside line numbers at most
    /// `number_width` wide.
    fn of(style: &VirtualEditorStyle<'_>, number_width: f32) -> Self {
        let lane = Self::lane(style);
        let number_right = style.gutter_width - lane;
        Self {
            mark_side: Self::mark_side(style),
            mark_center: ((number_right - number_width) * 0.5).max(lane * 0.5),
            number_right,
            fold_center: style.gutter_width - lane * 0.5,
        }
    }
}

/// Width of the number of the last of `lines`, in characters `char_width`
/// wide.
fn line_number_width(lines: usize, char_width: f32) -> f32 {
    (lines.max(1).ilog10() + 1) as f32 * char_width
}

/// `style` with a gutter wide enough for its two lanes and the number of the
/// last of `lines`, in characters `char_width` wide: a deck of hundreds of
/// thousands of lines shows its line numbers whole.
fn gutter_fitting<'s, 'a>(
    style: &'s VirtualEditorStyle<'a>,
    lines: usize,
    char_width: f32,
) -> std::borrow::Cow<'s, VirtualEditorStyle<'a>> {
    let needed = 2.0 * GutterLanes::lane(style) + line_number_width(lines, char_width);
    if needed <= style.gutter_width {
        return std::borrow::Cow::Borrowed(style);
    }
    let mut fitted = style.clone();
    fitted.gutter_width = needed.ceil();
    std::borrow::Cow::Owned(fitted)
}

fn monospace_advance(ui: &Ui, font: &FontId) -> f32 {
    ui.fonts_mut(|fonts| {
        fonts
            .layout_no_wrap("M".to_owned(), font.clone(), Color32::WHITE)
            .size()
            .x
    })
}

/// The line under `pointer` and the column whose start is nearest it.
fn hit_test(
    model: &TextDocumentModel,
    rows: &wrap::Rows,
    pointer: egui::Pos2,
    origin: egui::Pos2,
    viewport: egui::Rect,
    style: &VirtualEditorStyle<'_>,
    char_width: f32,
) -> (usize, usize) {
    let row = ((pointer.y - origin.y) / style.line_height)
        .floor()
        .max(0.0) as usize;
    let cell = hit_cell(pointer, origin, viewport, style, char_width);
    match rows.span(model, row) {
        Some(span) => (span.line, span.column_at(model, cell)),
        None => {
            let line = model.line_count().saturating_sub(1);
            (line, model.column_nearest_cell(line, cell))
        }
    }
}

/// The display cell under `pointer`, with the fraction of it the pointer is
/// across.
fn hit_cell(
    pointer: egui::Pos2,
    origin: egui::Pos2,
    viewport: egui::Rect,
    style: &VirtualEditorStyle<'_>,
    char_width: f32,
) -> f32 {
    let code_origin_x = origin.x + style.gutter_width + style.code_left_padding;
    ((pointer.x - code_origin_x + viewport.left().min(0.0)) / char_width).max(0.0)
}

fn handle_event(
    ui: &Ui,
    session: &mut VirtualEditorSession,
    event: egui::Event,
    keys: &KeyContext,
    outcome: &mut InputOutcome,
) {
    let editable = keys.editable;
    // The keys and the text an input method takes never come here, so one
    // that does is not part of the composition it left open.
    if matches!(
        event,
        egui::Event::Key { pressed: true, .. }
            | egui::Event::Text(_)
            | egui::Event::Paste(_)
            | egui::Event::Cut
            | egui::Event::Copy
    ) {
        end_composition(ui, session);
    }
    match event {
        egui::Event::Copy => copy_selection(ui, &session.model),
        egui::Event::Cut if editable => {
            copy_selection(ui, &session.model);
            session.model.insert_at_selections("");
            outcome.caret_moved = true;
        }
        egui::Event::Paste(text) if editable && !text.is_empty() => {
            paste(session, &text);
            outcome.caret_moved = true;
        }
        egui::Event::Text(text)
            if editable && !text.is_empty() && !text.chars().any(char::is_control) =>
        {
            grow_maximum_cells_for_insertion(session, &text);
            if !type_paired(&mut session.model, &text, keys.now, keys.syntax) {
                session.model.keystroke(Keystroke::Typing, &text, keys.now);
            }
            if keys.syntax == EditorSyntax::VerilogA {
                dedent_after_typing(&mut session.model, &text);
            }
            session.preferred_column = None;
            outcome.caret_moved = true;
        }
        egui::Event::Key {
            key,
            pressed: true,
            modifiers,
            ..
        } => {
            if let Some(action) = keymap::key_action(keys.os, key, modifiers) {
                session.touch.show_handles(false);
                apply_key_action(ui, session, action, keys, outcome);
            }
        }
        egui::Event::Ime(event) if editable => {
            handle_ime(session, event);
            outcome.caret_moved = true;
        }
        // Text typed or pasted into a document that cannot be edited
        // changes nothing; the owner says why.
        egui::Event::Text(text) | egui::Event::Paste(text)
            if !editable && !text.is_empty() && !text.chars().any(char::is_control) =>
        {
            outcome.refused_edit = true;
        }
        _ => {}
    }
}

fn grow_maximum_cells_for_insertion(session: &mut VirtualEditorSession, inserted: &str) {
    let inserted_columns = inserted
        .split(['\r', '\n'])
        .map(|line| {
            line.chars().fold(0, |cell, character| {
                cell + super::text_document_model::char_cells(character, cell)
            })
        })
        .max()
        .unwrap_or(0);
    let existing_columns = session.model.maximum_selected_line_cells();
    session.maximum_cells = session
        .maximum_cells
        .max(existing_columns.saturating_add(inserted_columns));
}

fn apply_key_action(
    ui: &Ui,
    session: &mut VirtualEditorSession,
    action: KeyAction,
    keys: &KeyContext,
    outcome: &mut InputOutcome,
) {
    let editable = keys.editable;
    match action {
        KeyAction::SelectAll => {
            session.model.set_selections(vec![TextSelection {
                anchor: 0,
                cursor: session.model.len_chars(),
            }]);
        }
        KeyAction::Undo | KeyAction::Redo if editable => {
            step_history(
                session,
                if action == KeyAction::Undo {
                    StandardCommand::Undo
                } else {
                    StandardCommand::Redo
                },
            );
            outcome.caret_moved = true;
        }
        KeyAction::Copy => copy_selection(ui, &session.model),
        KeyAction::Cut if editable => {
            copy_selection(ui, &session.model);
            session.model.insert_at_selections("");
            outcome.caret_moved = true;
        }
        KeyAction::Move { motion, extend } => {
            let rows = keys.page_rows.max(1) as isize;
            match motion {
                Motion::Backward(reach) | Motion::Forward(reach) => {
                    let forward = matches!(motion, Motion::Forward(_));
                    match reach {
                        Reach::Character => {
                            move_horizontal(&mut session.model, forward, extend, false);
                        }
                        Reach::Word => move_horizontal(&mut session.model, forward, extend, true),
                        Reach::LineEdge => {
                            move_line_edge(&mut session.model, forward, extend, false);
                        }
                    }
                    session.preferred_column = None;
                }
                Motion::Up => move_vertical(session, -1, extend),
                Motion::Down => move_vertical(session, 1, extend),
                Motion::PageUp => {
                    move_vertical(session, -rows, extend);
                    outcome.page_rows -= rows;
                }
                Motion::PageDown => {
                    move_vertical(session, rows, extend);
                    outcome.page_rows += rows;
                }
                Motion::DocumentStart | Motion::DocumentEnd => {
                    let end = motion == Motion::DocumentEnd;
                    move_line_edge(&mut session.model, end, extend, true);
                    session.preferred_column = None;
                }
            }
            outcome.caret_moved = true;
        }
        KeyAction::Delete { forward, reach } if editable => {
            match (reach, forward) {
                (Reach::Character, false) => {
                    if !delete_empty_pair(&mut session.model) {
                        session
                            .model
                            .keystroke(Keystroke::DeletingBackward, "", keys.now);
                    }
                }
                (Reach::Character, true) => {
                    session
                        .model
                        .keystroke(Keystroke::DeletingForward, "", keys.now);
                }
                (Reach::Word | Reach::LineEdge, _) => {
                    delete_to(&mut session.model, forward, reach);
                }
            }
            session.preferred_column = None;
            outcome.caret_moved = true;
        }
        KeyAction::Newline if editable => {
            if keys.syntax == EditorSyntax::VerilogA {
                dedent_closing_word_at_caret(&mut session.model);
            }
            insert_smart_newline(&mut session.model, keys.syntax, session.indentation);
            session.preferred_column = None;
            outcome.caret_moved = true;
        }
        KeyAction::Indent if editable && !keys.tab_moves_focus => {
            indent_at_selections(&mut session.model, keys.syntax, session.indentation);
            session.preferred_column = None;
            outcome.caret_moved = true;
        }
        KeyAction::Outdent if editable && !keys.tab_moves_focus => {
            apply_model_structural(
                &mut session.model,
                keys.syntax,
                session.indentation,
                StructuralCommand::Outdent,
            );
            session.preferred_column = None;
            outcome.caret_moved = true;
        }
        KeyAction::Escape => {
            // Escape takes back the last thing a press added: extra carets,
            // then the selection. With nothing left to collapse it hands
            // the keyboard back, as it does everywhere else.
            let selections = session.model.selections();
            if selections.len() > 1 {
                let primary = selections
                    .last()
                    .copied()
                    .unwrap_or(TextSelection::caret(0));
                session.model.set_selections(vec![primary]);
                outcome.escape_used = true;
            } else if let Some(primary) = selections.last().copied()
                && !primary.range().is_empty()
            {
                session
                    .model
                    .set_selections(vec![TextSelection::caret(primary.cursor)]);
                outcome.escape_used = true;
            } else {
                outcome.release_focus = true;
            }
        }
        KeyAction::ToggleTabMovesFocus => {
            outcome.toggle_tab_moves_focus = !outcome.toggle_tab_moves_focus;
        }
        _ => {}
    }
}

/// The character that closes `opening`, for the pairs typing completes:
/// parentheses, brackets, braces and quotes.
const fn closing_of(opening: char) -> Option<char> {
    match opening {
        '(' => Some(')'),
        '[' => Some(']'),
        '{' => Some('}'),
        '"' => Some('"'),
        '\'' => Some('\''),
        _ => None,
    }
}

/// Type `text` as one of a pair, as code editors do, and say whether it was:
/// an opening character around each selection wraps it; at carets before a
/// blank, a closing character or the line's end it brings its closing
/// character with it, the caret between them (a quote only where it does
/// not follow a word); and a closing character typed where the same one
/// already stands steps over it. In Verilog-A `'` starts a based number
/// (`'hFF`), never a quotation, so it is typed as it is.
fn type_paired(model: &mut TextDocumentModel, text: &str, now: f64, syntax: EditorSyntax) -> bool {
    let mut characters = text.chars();
    let (Some(typed), None) = (characters.next(), characters.next()) else {
        return false;
    };
    if typed == '\'' && syntax == EditorSyntax::VerilogA {
        return false;
    }
    let selections = model.selections().to_vec();
    let carets = selections
        .iter()
        .all(|selection| selection.range().is_empty());
    let closes = matches!(typed, ')' | ']' | '}' | '"' | '\'');
    if carets
        && closes
        && selections
            .iter()
            .all(|selection| model.char_at(selection.cursor) == Some(typed))
    {
        model.move_carets_typing(1);
        return true;
    }
    let Some(closing) = closing_of(typed) else {
        return false;
    };
    if !carets {
        let wrapped = selections
            .iter()
            .map(|selection| format!("{typed}{}{closing}", model.selected_text(*selection)))
            .collect::<Vec<_>>();
        let lengths = wrapped
            .iter()
            .map(|text| text.chars().count())
            .collect::<Vec<_>>();
        if !model.replace_at_selections(&wrapped) {
            return false;
        }
        // The text wrapped stays selected, inside its pair.
        let inside = model
            .selections()
            .iter()
            .zip(&lengths)
            .map(|(after, length)| TextSelection {
                anchor: after.cursor + 1 - length,
                cursor: after.cursor - 1,
            })
            .collect();
        model.set_selections(inside);
        return true;
    }
    let quote = typed == closing;
    let fits = selections.iter().all(|selection| {
        let next = model.char_at(selection.cursor);
        let before = selection
            .cursor
            .checked_sub(1)
            .and_then(|index| model.char_at(index));
        next.is_none_or(|next| next.is_whitespace() || matches!(next, ')' | ']' | '}' | ',' | ';'))
            && (!quote || before.is_none_or(|before| !is_word_character(before) && before != typed))
    });
    if !fits || !model.keystroke(Keystroke::Typing, &format!("{typed}{closing}"), now) {
        return false;
    }
    model.move_carets_typing(-1);
    true
}

/// Backspace between the two characters of an empty pair deletes both.
fn delete_empty_pair(model: &mut TextDocumentModel) -> bool {
    let selections = model.selections().to_vec();
    let in_empty_pairs = selections.iter().all(|selection| {
        selection.range().is_empty()
            && selection.cursor > 0
            && model
                .char_at(selection.cursor - 1)
                .and_then(closing_of)
                .is_some_and(|closing| model.char_at(selection.cursor) == Some(closing))
    });
    if !in_empty_pairs {
        return false;
    }
    model.set_selections(
        selections
            .iter()
            .map(|selection| TextSelection {
                anchor: selection.cursor - 1,
                cursor: selection.cursor + 1,
            })
            .collect(),
    );
    model.insert_at_selections("")
}

/// Delete from each caret to the word boundary or the line edge in the
/// direction asked. A caret already on the line edge deletes the line break
/// instead, so the key keeps working across lines. Selections delete
/// themselves.
fn delete_to(model: &mut TextDocumentModel, forward: bool, reach: Reach) {
    let selections = model
        .selections()
        .iter()
        .copied()
        .map(|selection| {
            if !selection.range().is_empty() {
                return selection;
            }
            let cursor = selection.cursor;
            let line = model.line_column_for_char(cursor).0;
            let line_range = model
                .line_content_char_range(line)
                .unwrap_or(cursor..cursor);
            let target = if forward {
                if cursor >= line_range.end {
                    model.next_character(cursor)
                } else if reach == Reach::Word {
                    next_boundary(model, cursor, true).min(line_range.end)
                } else {
                    line_range.end
                }
            } else if cursor <= line_range.start {
                model.previous_character(cursor)
            } else if reach == Reach::Word {
                previous_boundary(model, cursor, true).max(line_range.start)
            } else {
                line_range.start
            };
            TextSelection {
                anchor: target,
                cursor,
            }
        })
        .collect();
    model.set_selections(selections);
    model.insert_at_selections("");
}

fn handle_standard_command(
    ui: &Ui,
    editor_id: egui::Id,
    session: &mut VirtualEditorSession,
    command: StandardCommand,
    editable: bool,
) {
    match command {
        StandardCommand::Undo | StandardCommand::Redo if editable => {
            step_history(session, command);
        }
        StandardCommand::Copy => copy_selection(ui, &session.model),
        StandardCommand::Cut if editable => {
            copy_selection(ui, &session.model);
            session.model.insert_at_selections("");
        }
        StandardCommand::Paste if editable => request_paste(ui.ctx(), editor_id),
        StandardCommand::Delete if editable => {
            session.model.delete_forward();
            session.preferred_column = None;
        }
        StandardCommand::SelectAll => session.model.set_selections(vec![TextSelection {
            anchor: 0,
            cursor: session.model.len_chars(),
        }]),
        _ => {}
    }
}

/// Put `text` where the selections are, in the document's line breaks.
fn paste(session: &mut VirtualEditorSession, text: &str) {
    let text = normalize_newlines(text, session.model.preferred_newline());
    grow_maximum_cells_for_insertion(session, &text);
    session.model.insert_at_selections(&text);
    session.preferred_column = None;
}

/// What a browser's clipboard answered a menu's Paste with.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum BrowserPaste {
    Text(String),
    /// The page may not read the clipboard: the browser refused, the reader
    /// declined, or the browser has no way for a page to ask.
    Refused,
}

/// Edit > Paste. The desktop hands the clipboard to the focused editor as
/// a paste of its own; a browser gives a page the clipboard on the
/// keyboard's paste alone, and to a menu only when the page asks, answering
/// after this frame.
#[cfg(not(target_arch = "wasm32"))]
fn request_paste(ctx: &egui::Context, _editor_id: egui::Id) {
    ctx.send_viewport_cmd(egui::ViewportCommand::RequestPaste);
}

#[cfg(target_arch = "wasm32")]
fn request_paste(ctx: &egui::Context, editor_id: egui::Id) {
    let ctx = ctx.clone();
    rspice_app_services::workbench::browser::clipboard::read_text(move |text| {
        deliver_browser_paste(
            &ctx,
            editor_id,
            text.map_or(BrowserPaste::Refused, BrowserPaste::Text),
        );
    });
}

/// Hand the clipboard's answer to the editor `editor_id`, which pastes the
/// text, or says it was refused, the next time it is drawn.
pub fn deliver_browser_paste(ctx: &egui::Context, editor_id: egui::Id, answer: BrowserPaste) {
    ctx.data_mut(|data| data.insert_temp(browser_paste_id(editor_id), answer));
    ctx.request_repaint();
}

fn take_browser_paste(ctx: &egui::Context, editor_id: egui::Id) -> Option<BrowserPaste> {
    let id = browser_paste_id(editor_id);
    ctx.data_mut(|data| {
        let answer = data.get_temp::<BrowserPaste>(id);
        data.remove::<BrowserPaste>(id);
        answer
    })
}

fn browser_paste_id(editor_id: egui::Id) -> egui::Id {
    editor_id.with("browser-paste")
}

/// What the owner says when the browser refused a menu's Paste: the
/// keyboard's paste, which a browser always gives a page.
pub fn paste_refused_text(
    ctx: &egui::Context,
    messages: crate::workbench::localization::MessageCatalog,
) -> String {
    // Written as the menus write a key, as the Paste row beside it does.
    let key =
        rspice_app_state::state::shortcuts::ShortcutStroke::new(egui::Key::V, true, false, false)
            .display_label_for(ctx.os());
    messages.format(
        crate::workbench::localization::MessageId::EditorPasteRefused,
        &[("key", &key)],
    )
}

/// Undo or redo one step of the editor's own history, or say that it had
/// none so the owner can step its own.
fn step_history(session: &mut VirtualEditorSession, command: StandardCommand) {
    let stepped = !session.owner_history
        && if command == StandardCommand::Undo {
            session.model.undo()
        } else {
            session.model.redo()
        };
    if !stepped {
        session.unanswered_history = Some(command);
    }
}

fn apply_model_structural(
    model: &mut TextDocumentModel,
    syntax: EditorSyntax,
    indentation: Indentation,
    command: StructuralCommand,
) -> bool {
    // Go to matching moves the caret, not lines: the pair finder answers
    // it. A block comment wraps characters, not lines: its own module does.
    if matches!(
        command,
        StructuralCommand::MatchBracket | StructuralCommand::ToggleBlockComment
    ) {
        return false;
    }
    let groups = structural_line_groups(model);
    let (Some(first), Some(last)) = (groups.first(), groups.last()) else {
        return false;
    };
    // A command reads and rewrites the lines it acts on and, for a move,
    // the line either side it trades places with. Only those lines are
    // taken out of the document and put back, so the cost of a command
    // follows the lines it touches, not the length of the document.
    let read = first.start.saturating_sub(1)..last.end.saturating_add(1);
    let rewritten = rewrite_lines(model, syntax, indentation, command, &groups, read);
    if rewritten.changed {
        model.replace_range_transaction(rewritten.window, &rewritten.source, rewritten.selections)
    } else {
        model.set_selections(rewritten.selections);
        false
    }
}

/// What a line command makes of the lines it reads.
struct RewrittenLines {
    /// The characters of the document it read.
    window: Range<usize>,
    /// What stands there after it.
    source: String,
    /// The document's selections after it.
    selections: Vec<TextSelection>,
    changed: bool,
}

/// `command` on each of the `groups` of lines, which lie within the lines
/// `read`.
fn rewrite_lines(
    model: &TextDocumentModel,
    syntax: EditorSyntax,
    indentation: Indentation,
    command: StructuralCommand,
    groups: &[Range<usize>],
    read: Range<usize>,
) -> RewrittenLines {
    let line_start = |line: usize| {
        if line < model.line_count() {
            model.char_at_line_column(line, 0)
        } else {
            model.len_chars()
        }
    };
    let window = line_start(read.start)..line_start(read.end);
    let window_byte = model.char_to_byte(window.start);
    let mut source = model.text_range(window.clone());
    let mut changed = vec![false; groups.len()];
    // From the last group up, so that no group's lines have moved when its
    // turn comes.
    for (group, changed) in groups.iter().zip(&mut changed).rev() {
        let start = model.char_to_byte(line_start(group.start)) - window_byte;
        let end = model.char_to_byte(line_start(group.end)) - window_byte;
        *changed = apply_structural_command(&mut source, start..end, syntax, indentation, command);
    }
    // How many lines down each group's selections went: with their lines, and
    // by what the groups above gained or lost.
    let mut above = 0_isize;
    let shifts = groups
        .iter()
        .zip(&changed)
        .map(|(group, changed)| {
            let lines = group.len() as isize;
            let (own, gained) = match command {
                _ if !changed => (0, 0),
                StructuralCommand::MoveLineUp => (-1, 0),
                StructuralCommand::MoveLineDown => (1, 0),
                StructuralCommand::DuplicateLine => (lines, lines),
                StructuralCommand::DeleteLine => (0, -lines),
                _ => (0, 0),
            };
            let shift = above + own;
            above += gained;
            shift
        })
        .collect::<Vec<_>>();
    let selections = selections_after_line_command(
        model,
        command,
        groups,
        &shifts,
        (read.start, window.start),
        &source,
    );
    RewrittenLines {
        window,
        source,
        selections,
        changed: changed.contains(&true),
    }
}

/// Tab in the source: while every selection lies on one line, indentation
/// at each caret up to the next indent stop, replacing what is selected;
/// once a selection spans lines, those whole lines indent.
fn indent_at_selections(
    model: &mut TextDocumentModel,
    syntax: EditorSyntax,
    indentation: Indentation,
) {
    let spans_lines = model.selections().iter().any(|selection| {
        let range = selection.range();
        model.line_column_for_char(range.start).0 != model.line_column_for_char(range.end).0
    });
    if spans_lines {
        apply_model_structural(model, syntax, indentation, StructuralCommand::Indent);
        return;
    }
    let padding = model
        .selections()
        .iter()
        .map(|selection| match indentation {
            Indentation::Tab => "\t".to_owned(),
            Indentation::Spaces(_) => {
                let stop = indentation.cells();
                let column = model.line_column_for_char(selection.range().start).1;
                " ".repeat(stop - column % stop)
            }
        })
        .collect::<Vec<_>>();
    model.replace_at_selections(&padding);
}

/// The model's selections after a line command wrote `source` over the lines
/// that began at line `window.0` and character `window.1`, and moved those of
/// each of the `groups` down by its shift. Each end keeps its line and the
/// text it sits before: a caret moves with its text, and a selection that
/// starts where indentation or a comment mark goes keeps that inside it. A
/// caret in a line that is deleted keeps its column in the line that takes
/// its place.
fn selections_after_line_command(
    model: &TextDocumentModel,
    command: StructuralCommand,
    groups: &[Range<usize>],
    shifts: &[isize],
    window: (usize, usize),
    source: &str,
) -> Vec<TextSelection> {
    let (first_line, window_start) = window;
    let mut starts = vec![0];
    let mut lengths = Vec::new();
    let mut length = 0;
    let mut characters = 0;
    for character in source.chars() {
        characters += 1;
        if character == '\n' {
            lengths.push(length);
            starts.push(characters);
            length = 0;
        } else if character != '\r' {
            length += 1;
        }
    }
    lengths.push(length);
    // The end of the lines rewritten stands in for a line past the last.
    let place = |line: usize, column: usize| {
        let local = line - first_line;
        window_start
            + match (starts.get(local), lengths.get(local)) {
                (Some(start), Some(length)) => start + column.min(*length),
                _ => characters,
            }
    };
    let carry = |index: usize, shift: isize, starts_selection: bool| {
        let (line, column) = model.line_column_for_char(index);
        let to = line.saturating_add_signed(shift);
        if !matches!(
            command,
            StructuralCommand::Indent
                | StructuralCommand::Outdent
                | StructuralCommand::ToggleComment
        ) {
            return place(to, column);
        }
        // The one place in the line where it grew or shrank.
        let text = model
            .line_content_char_range(line)
            .map(|range| model.text_range(range))
            .unwrap_or_default();
        let at = if command == StructuralCommand::ToggleComment {
            leading_blanks(&text)
        } else {
            0
        };
        let before = text.chars().count();
        let after = lengths.get(line - first_line).copied().unwrap_or(before);
        let column = if column < at || (column == at && starts_selection) {
            column
        } else if after >= before {
            column + (after - before)
        } else {
            column.saturating_sub(before - after).max(at)
        };
        place(to, column)
    };
    model
        .selections()
        .iter()
        .map(|selection| {
            let range = selection.range();
            let line = model.line_column_for_char(range.start).0;
            let group = groups.partition_point(|group| group.end <= line);
            let shift = shifts.get(group).copied().unwrap_or(0);
            if command == StructuralCommand::DeleteLine {
                let column = model.line_column_for_char(selection.cursor).1;
                let line = groups.get(group).map_or(line, |group| group.start);
                return TextSelection::caret(place(line.saturating_add_signed(shift), column));
            }
            let selected = !range.is_empty();
            let start = carry(range.start, shift, selected);
            let end = carry(range.end, shift, false);
            if selection.anchor <= selection.cursor {
                TextSelection {
                    anchor: start,
                    cursor: end,
                }
            } else {
                TextSelection {
                    anchor: end,
                    cursor: start,
                }
            }
        })
        .collect()
}

fn structural_line_groups(model: &TextDocumentModel) -> Vec<Range<usize>> {
    let mut groups = model
        .selections()
        .iter()
        .copied()
        .map(|selection| {
            let range = selection.range();
            let start_line = model.line_column_for_char(range.start).0;
            let (end_line, end_column) = model.line_column_for_char(range.end);
            let end = if range.end > range.start && end_column == 0 {
                end_line.max(start_line + 1)
            } else {
                end_line.saturating_add(1)
            };
            start_line..end.min(model.line_count())
        })
        .collect::<Vec<_>>();
    groups.sort_by_key(|range| (range.start, range.end));
    let mut merged: Vec<Range<usize>> = Vec::with_capacity(groups.len());
    for group in groups {
        if let Some(previous) = merged.last_mut()
            && group.start <= previous.end
        {
            previous.end = previous.end.max(group.end);
        } else {
            merged.push(group);
        }
    }
    merged
}

fn copy_selection(ui: &Ui, model: &TextDocumentModel) {
    let selected = model
        .selections()
        .iter()
        .copied()
        .filter(|selection| !selection.range().is_empty())
        .map(|selection| model.selected_text(selection))
        .collect::<Vec<_>>();
    if !selected.is_empty() {
        ui.copy_text(selected.join(model.preferred_newline()));
    }
}

fn normalize_newlines(text: &str, newline: &str) -> String {
    if newline == "\n" {
        return text.replace("\r\n", "\n").replace('\r', "\n");
    }
    text.replace("\r\n", "\n")
        .replace('\r', "\n")
        .replace('\n', newline)
}

fn insert_smart_newline(
    model: &mut TextDocumentModel,
    syntax: EditorSyntax,
    step: Indentation,
) -> bool {
    let newline = model.preferred_newline();
    let replacements = model
        .selections()
        .iter()
        .copied()
        .map(|selection| {
            let insertion = selection.range().start;
            let line = model.line_column_for_char(insertion).0;
            let line_start = model
                .line_content_char_range(line)
                .map_or(insertion, |range| range.start);
            let prefix = model.text_range(line_start..insertion);
            let indentation = prefix
                .chars()
                .take_while(|character| matches!(character, ' ' | '\t'))
                .collect::<String>();
            let trimmed = prefix.trim_end();
            let opens_block = match syntax {
                EditorSyntax::VerilogA => leaves_block_open(trimmed),
                EditorSyntax::Spice => {
                    trimmed.split_ascii_whitespace().next().is_some_and(|head| {
                        matches!(
                            head.to_ascii_lowercase().as_str(),
                            ".subckt" | ".if" | ".control" | ".lib"
                        )
                    })
                }
                EditorSyntax::Spectre => {
                    trimmed.ends_with('{')
                        || trimmed.split_ascii_whitespace().next().is_some_and(|head| {
                            matches!(
                                head.to_ascii_lowercase().as_str(),
                                "subckt" | "inline" | "section"
                            )
                        })
                }
                EditorSyntax::Toml => false,
            };
            format!(
                "{newline}{indentation}{}",
                if opens_block { step.text() } else { "" }
            )
        })
        .collect::<Vec<_>>();
    model.replace_at_selections(&replacements)
}

fn move_horizontal(model: &mut TextDocumentModel, forward: bool, extend: bool, by_word: bool) {
    let selections = model
        .selections()
        .iter()
        .copied()
        .map(|selection| {
            let range = selection.range();
            let cursor = if !extend && !range.is_empty() {
                if forward { range.end } else { range.start }
            } else if forward {
                next_boundary(model, selection.cursor, by_word)
            } else {
                previous_boundary(model, selection.cursor, by_word)
            };
            TextSelection {
                anchor: if extend { selection.anchor } else { cursor },
                cursor,
            }
        })
        .collect();
    model.set_selections(selections);
}

/// Where a move forward from `cursor` ends: past one character, or, by word,
/// past the blanks there and the word or the punctuation after them.
fn next_boundary(model: &TextDocumentModel, cursor: usize, by_word: bool) -> usize {
    if !by_word {
        return model.next_character(cursor);
    }
    let mut crossed = None;
    let mut at = cursor;
    while let Some(character) = model.char_at(at) {
        if !crosses(&mut crossed, character) {
            break;
        }
        at = model.next_character(at);
    }
    at
}

/// [`next_boundary`] for a move backward.
fn previous_boundary(model: &TextDocumentModel, cursor: usize, by_word: bool) -> usize {
    if !by_word {
        return model.previous_character(cursor);
    }
    let mut crossed = None;
    let mut at = cursor;
    while at > 0 {
        let before = model.previous_character(at);
        let character = model.char_at(before);
        if !character.is_some_and(|character| crosses(&mut crossed, character)) {
            break;
        }
        at = before;
    }
    at
}

/// Whether a move by word goes on over `character`: over blanks until it
/// meets something else, and then over what is of that kind, a word or a run
/// of punctuation. `crossed` is whether that is a word, once it is met.
fn crosses(crossed: &mut Option<bool>, character: char) -> bool {
    if character.is_whitespace() {
        return crossed.is_none();
    }
    let word = is_word_character(character);
    *crossed.get_or_insert(word) == word
}

fn is_word_character(character: char) -> bool {
    character.is_alphanumeric() || matches!(character, '_' | '$')
}

/// Move every caret `delta` rows on screen, so a folded region counts as the
/// one row it shows.
/// Move each caret `delta` rows, keeping to the display cell along its row
/// that vertical moves keep. Wrapped, a row is a stretch of a line.
fn move_vertical(session: &mut VirtualEditorSession, delta: isize, extend: bool) {
    session.rows.refresh(&session.model);
    let selections = session.model.selections().to_vec();
    let mut moved = Vec::with_capacity(selections.len());
    let last_row = session.rows.count(&session.model).saturating_sub(1);
    for selection in selections {
        let row_cell = row_cell_for_char(session, selection.cursor);
        let target = row_cell.and_then(|(row, cell)| {
            let preferred = *session.preferred_column.get_or_insert(cell);
            let span = session.rows.span(
                &session.model,
                row.saturating_add_signed(delta).min(last_row),
            )?;
            Some((span.line, span.column_at(&session.model, preferred as f32)))
        });
        // A caret in a folded line moves by whole lines.
        let (target_line, column) = target.unwrap_or_else(|| {
            let (line, cell) = session.model.line_cell_for_char(selection.cursor);
            let preferred = *session.preferred_column.get_or_insert(cell);
            let line = line
                .saturating_add_signed(delta)
                .min(session.model.line_count().saturating_sub(1));
            (
                line,
                session.model.column_nearest_cell(line, preferred as f32),
            )
        });
        let cursor = session.model.char_at_line_column(target_line, column);
        moved.push(TextSelection {
            anchor: if extend { selection.anchor } else { cursor },
            cursor,
        });
    }
    session.model.set_selections(moved);
}

fn move_line_edge(model: &mut TextDocumentModel, end: bool, extend: bool, document: bool) {
    let selections = model
        .selections()
        .iter()
        .copied()
        .map(|selection| {
            let cursor = if document {
                if end { model.len_chars() } else { 0 }
            } else {
                let line = model.line_column_for_char(selection.cursor).0;
                model
                    .line_content_char_range(line)
                    .map_or(
                        selection.cursor,
                        |range| if end { range.end } else { range.start },
                    )
            };
            TextSelection {
                anchor: if extend { selection.anchor } else { cursor },
                cursor,
            }
        })
        .collect();
    model.set_selections(selections);
}

/// Fold the selected lines. A caret, or a selection within one line, folds
/// the innermost block around its line that is not folded already.
fn fold_selection(session: &mut VirtualEditorSession, syntax: EditorSyntax) {
    let Some(selection) = session.model.selections().last().copied() else {
        return;
    };
    let start = session
        .model
        .line_column_for_char(selection.range().start)
        .0;
    let end = session
        .model
        .line_column_for_char(selection.range().end)
        .0
        .saturating_add(1);
    if end > start + 1 {
        session.model.fold_lines(start, end);
        return;
    }
    let mut around = discover_fold_regions(&session.model, syntax)
        .into_iter()
        .filter(|(first, last)| *first <= start && start < *last)
        .collect::<Vec<_>>();
    around.sort_unstable_by_key(|&(first, last)| (std::cmp::Reverse(first), last));
    for (first, last) in around {
        if session.model.fold_lines(first, last) {
            return;
        }
    }
}

fn handle_view_command(
    session: &mut VirtualEditorSession,
    syntax: EditorSyntax,
    command: EditorViewCommand,
) {
    match command {
        EditorViewCommand::FoldSelection => fold_selection(session, syntax),
        EditorViewCommand::UnfoldAtCaret => {
            let cursor = session
                .model
                .selections()
                .last()
                .map_or(0, |selection| selection.cursor);
            let line = session.model.line_column_for_char(cursor).0;
            session.model.unfold_at_line(line);
        }
        EditorViewCommand::FoldAll => {
            session.model.unfold_all();
            for (start, end) in discover_fold_regions(&session.model, syntax) {
                session.model.fold_lines(start, end);
            }
        }
        EditorViewCommand::UnfoldAll => {
            session.model.unfold_all();
        }
    }
}

fn discover_fold_regions(model: &TextDocumentModel, syntax: EditorSyntax) -> Vec<(usize, usize)> {
    match syntax {
        EditorSyntax::Toml => toml_fold_regions(model),
        EditorSyntax::Spice => delimited_fold_regions(
            model,
            &[
                (".subckt", ".ends"),
                (".control", ".endc"),
                (".if", ".endif"),
            ],
        ),
        EditorSyntax::Spectre => {
            delimited_fold_regions(model, &[("subckt", "ends"), ("section", "endsection")])
        }
        EditorSyntax::VerilogA => veriloga_fold_regions(model),
    }
}

fn toml_fold_regions(model: &TextDocumentModel) -> Vec<(usize, usize)> {
    let mut regions = Vec::new();
    let mut previous_heading = None;
    for (line, text) in model.line_slices().enumerate() {
        if !text.to_string().trim_start().starts_with('[') {
            continue;
        }
        if let Some(start) = previous_heading
            && line > start + 1
        {
            regions.push((start, line));
        }
        previous_heading = Some(line);
    }
    if let Some(start) = previous_heading
        && model.line_count() > start + 1
    {
        regions.push((start, model.line_count()));
    }
    regions
}

fn delimited_fold_regions(
    model: &TextDocumentModel,
    delimiters: &[(&str, &str)],
) -> Vec<(usize, usize)> {
    let mut stack = Vec::<(usize, usize)>::new();
    let mut regions = Vec::new();
    for (line, text) in model.line_slices().enumerate() {
        let text = text.to_string();
        let head = text
            .split_whitespace()
            .next()
            .unwrap_or_default()
            .to_ascii_lowercase();
        if let Some((kind, _)) = delimiters
            .iter()
            .enumerate()
            .find(|(_, (open, _))| head == *open)
        {
            stack.push((kind, line));
            continue;
        }
        if let Some((kind, _)) = delimiters
            .iter()
            .enumerate()
            .find(|(_, (_, close))| head == *close)
            && let Some(position) = stack.iter().rposition(|(opened, _)| *opened == kind)
        {
            let (_, start) = stack.remove(position);
            if line + 1 > start + 1 {
                regions.push((start, line + 1));
            }
        }
    }
    regions.sort_unstable();
    regions
}

fn handle_ime(session: &mut VirtualEditorSession, event: egui::ImeEvent) {
    match event {
        egui::ImeEvent::Preedit {
            text,
            active_range_chars,
        } => {
            let before = session.ime.as_ref().map_or_else(
                || session.model.clone(),
                |composition| composition.before.clone(),
            );
            session.model = before.clone();
            if text.is_empty() {
                session.ime = None;
                return;
            }
            grow_maximum_cells_for_insertion(session, &text);
            session.model.insert_at_selections(&text);
            let length = text.chars().count();
            let preedit_ranges = session
                .model
                .selections()
                .iter()
                .map(|selection| selection.cursor.saturating_sub(length)..selection.cursor)
                .collect();
            session.ime = Some(ImeComposition {
                before,
                preedit_ranges,
                active_range: active_range_chars,
            });
        }
        egui::ImeEvent::DeleteSurrounding {
            before_chars,
            after_chars,
        } => {
            // Update the committed text underneath a temporary preedit, so
            // the next composition update or commit retains the deletion.
            let preedit = session.ime.take().and_then(|composition| {
                let text = composition
                    .preedit_ranges
                    .first()
                    .map(|range| session.model.text_range(range.clone()));
                session.model = composition.before;
                text.map(|text| egui::ImeEvent::Preedit {
                    text,
                    active_range_chars: composition.active_range,
                })
            });
            session.model.delete_surrounding(before_chars, after_chars);
            if let Some(preedit) = preedit {
                handle_ime(session, preedit);
            }
        }
        egui::ImeEvent::Commit(text) => {
            if let Some(composition) = session.ime.take() {
                session.model = composition.before;
            }
            if !text.is_empty() {
                grow_maximum_cells_for_insertion(session, &text);
                session.model.insert_at_selections(&text);
            }
        }
        #[allow(deprecated)]
        egui::ImeEvent::Enabled | egui::ImeEvent::Disabled => {}
    }
}

/// Underline the stretch `mark` covers, along `underline`: an error with a
/// zigzag, a warning with a solid rule, and a note or a hint with a dotted
/// one, so the shape says the severity as well as the ink does.
fn paint_source_mark(
    painter: &egui::Painter,
    model: &TextDocumentModel,
    mark: &SourceMark,
    code_origin_x: f32,
    underline: f32,
    char_width: f32,
    style: &VirtualEditorStyle<'_>,
) {
    use rspice_vocabulary::diagnostics::DiagnosticSeverity;

    /// Half a zigzag's period and a dotted rule's pitch.
    const STEP: f32 = 2.0;
    let start = model.cell_at(mark.line, mark.columns.start);
    let end = model
        .cell_at(mark.line, mark.columns.end.max(mark.columns.start + 1))
        .max(start + 1);
    let clip = painter.clip_rect();
    let left = (code_origin_x + start as f32 * char_width).max(clip.left() - STEP);
    let right = (code_origin_x + end as f32 * char_width).min(clip.right() + STEP);
    if left >= right {
        return;
    }
    match mark.severity {
        DiagnosticSeverity::Error => {
            // The zigzag keeps its phase to the text, so it does not crawl
            // as the row scrolls sideways.
            let mut step = ((left - code_origin_x) / STEP).floor();
            let mut points = Vec::new();
            loop {
                let x = code_origin_x + step * STEP;
                let y = if step.rem_euclid(2.0) < 1.0 {
                    underline + 1.0
                } else {
                    underline - 1.0
                };
                points.push(egui::pos2(x.clamp(left, right), y));
                if x >= right {
                    break;
                }
                step += 1.0;
            }
            painter.add(egui::Shape::line(points, Stroke::new(1.0, style.error)));
        }
        DiagnosticSeverity::Warning => {
            painter.hline(left..=right, underline, Stroke::new(1.5, style.warning));
        }
        DiagnosticSeverity::Info | DiagnosticSeverity::Hint => {
            let mut x = code_origin_x + ((left - code_origin_x) / STEP).ceil() * STEP;
            while x <= right {
                painter.circle_filled(egui::pos2(x, underline), 0.7, style.text_dim);
                x += STEP * 1.5;
            }
        }
    }
}

fn paint_selections(
    painter: &egui::Painter,
    model: &TextDocumentModel,
    line: usize,
    row_rect: egui::Rect,
    code_origin_x: f32,
    char_width: f32,
    color: Color32,
) {
    let Some(line_range) = model.line_content_char_range(line) else {
        return;
    };
    for selection in model.selections() {
        let selection = selection.range();
        let start = selection.start.max(line_range.start);
        let end = selection.end.min(line_range.end);
        if start >= end {
            continue;
        }
        let x0 = code_origin_x + model.cell_at(line, start - line_range.start) as f32 * char_width;
        let x1 = code_origin_x + model.cell_at(line, end - line_range.start) as f32 * char_width;
        painter.rect_filled(
            egui::Rect::from_min_max(
                egui::pos2(x0, row_rect.top()),
                egui::pos2(x1.max(x0 + 1.0), row_rect.bottom()),
            ),
            0.0,
            color,
        );
    }
}

/// Fade the end of `row` at its right edge, or its left, into `background`.
fn paint_edge_fade(painter: &egui::Painter, row: egui::Rect, right: bool, background: Color32) {
    if row.width() <= EDGE_FADE_WIDTH {
        return;
    }
    let (inner, outer) = if right {
        (row.right() - EDGE_FADE_WIDTH, row.right())
    } else {
        (row.left() + EDGE_FADE_WIDTH, row.left())
    };
    let mut mesh = egui::Mesh::default();
    mesh.colored_vertex(egui::pos2(inner, row.top()), Color32::TRANSPARENT);
    mesh.colored_vertex(egui::pos2(outer, row.top()), background);
    mesh.colored_vertex(egui::pos2(outer, row.bottom()), background);
    mesh.colored_vertex(egui::pos2(inner, row.bottom()), Color32::TRANSPARENT);
    mesh.add_triangle(0, 1, 2);
    mesh.add_triangle(0, 2, 3);
    painter.add(mesh);
}

/// Box each place on `line` the name the reader went to is written.
fn paint_occurrences(
    painter: &egui::Painter,
    model: &TextDocumentModel,
    style: &VirtualEditorStyle<'_>,
    line: usize,
    row_rect: egui::Rect,
    code_origin_x: f32,
    char_width: f32,
) {
    let first = style.occurrences.partition_point(|span| span.line < line);
    for span in style.occurrences[first..]
        .iter()
        .take_while(|span| span.line == line)
    {
        let x0 = code_origin_x + model.cell_at(line, span.columns.start) as f32 * char_width;
        let x1 = code_origin_x + model.cell_at(line, span.columns.end) as f32 * char_width;
        let rect = egui::Rect::from_min_max(
            egui::pos2(x0, row_rect.top() + 1.0),
            egui::pos2(x1.max(x0 + char_width), row_rect.bottom() - 1.0),
        );
        painter.rect_filled(rect, 2.0, style.accent.gamma_multiply(OCCURRENCE_FILL));
        painter.rect_stroke(
            rect,
            2.0,
            Stroke::new(1.0, style.accent.gamma_multiply(OCCURRENCE_EDGE)),
            egui::StrokeKind::Inside,
        );
    }
}

/// The mark after a folded line's text: three dots in a small box, as other
/// editors draw it.
fn paint_fold_mark(painter: &egui::Painter, mark: egui::Rect, style: &VirtualEditorStyle<'_>) {
    painter.rect_filled(mark, 3.0, style.hover_background);
    painter.rect_stroke(
        mark,
        3.0,
        Stroke::new(1.0, style.border),
        egui::StrokeKind::Inside,
    );
    let radius = (mark.height() * 0.08).clamp(1.0, 1.6);
    let step = mark.width() / 4.0;
    for dot in 1..=3 {
        painter.circle_filled(
            egui::pos2(mark.left() + step * dot as f32, mark.center().y),
            radius,
            style.text_dim,
        );
    }
}

/// How much of the accent an occurrence's box fill and edge keep.
const OCCURRENCE_FILL: f32 = 0.16;
const OCCURRENCE_EDGE: f32 = 0.55;

/// Box the two ends of `pair` that stand on `line`: neutral, so a matched
/// bracket never reads as an occurrence of a name or a found match.
#[allow(clippy::too_many_arguments)]
fn paint_pair(
    painter: &egui::Painter,
    model: &TextDocumentModel,
    style: &VirtualEditorStyle<'_>,
    pair: &pairs::Pair,
    line: usize,
    row_rect: egui::Rect,
    code_origin_x: f32,
    char_width: f32,
) {
    for end in [&pair.at, &pair.partner] {
        let (on, start) = model.line_column_for_char(end.start);
        if on != line {
            continue;
        }
        let stop = start + (end.end - end.start);
        let x0 = code_origin_x + model.cell_at(line, start) as f32 * char_width;
        let x1 = code_origin_x + model.cell_at(line, stop) as f32 * char_width;
        let rect = egui::Rect::from_min_max(
            egui::pos2(x0, row_rect.top() + 1.0),
            egui::pos2(x1.max(x0 + char_width), row_rect.bottom() - 1.0),
        );
        painter.rect_filled(rect, 2.0, style.text.gamma_multiply(PAIR_FILL));
        painter.rect_stroke(
            rect,
            2.0,
            Stroke::new(1.0, style.text_dim.gamma_multiply(PAIR_EDGE)),
            egui::StrokeKind::Inside,
        );
    }
}

/// How much of the text's colour a matched pair's box fill keeps, and of
/// the dimmed text's its edge.
const PAIR_FILL: f32 = 0.10;
const PAIR_EDGE: f32 = 0.70;

fn paint_carets_and_ime(
    ui: &Ui,
    session: &VirtualEditorSession,
    focused: bool,
    editable: bool,
    origin: egui::Pos2,
    code_origin_x: f32,
    char_width: f32,
    style: &VirtualEditorStyle<'_>,
) {
    // A document that cannot be edited shows no caret: its selection is
    // what a reader works with.
    if !focused || !editable {
        return;
    }
    // Reduced motion holds the caret steady; otherwise it blinks from the
    // moment it last moved.
    let blinking = ui.style().animation_time > 0.0;
    let since_moved = (ui.input(|input| input.time) - session.caret_moved_at).max(0.0);
    let caret_visible = !blinking || (since_moved * 2.0).fract() < 0.62;
    let mut primary_caret_rect = None;
    for selection in session.model.selections() {
        let Some((visible_row, cell)) = row_cell_for_char(session, selection.cursor) else {
            continue;
        };
        let x = code_origin_x + cell as f32 * char_width;
        let y = origin.y + visible_row as f32 * style.line_height;
        let rect = egui::Rect::from_min_size(
            egui::pos2(x, y + 1.0),
            Vec2::new(1.25, style.line_height - 2.0),
        );
        if caret_visible {
            ui.painter().rect_filled(rect, 0.0, style.text);
        }
        primary_caret_rect = Some(rect);
    }
    if let Some(composition) = &session.ime {
        for range in &composition.preedit_ranges {
            let (line, start_column) = session.model.line_column_for_char(range.start);
            let (_, end_column) = session.model.line_column_for_char(range.end);
            let Some((visible_row, row_start)) =
                session.rows.row_of(&session.model, line, start_column)
            else {
                continue;
            };
            let row_start_cell = if row_start == 0 {
                0
            } else {
                session.model.cell_at(line, row_start)
            };
            let y = origin.y + (visible_row + 1) as f32 * style.line_height - 1.0;
            let x = |column: usize| {
                code_origin_x
                    + session
                        .model
                        .cell_at(line, column)
                        .saturating_sub(row_start_cell) as f32
                        * char_width
            };
            ui.painter().hline(
                x(start_column)..=x(end_column),
                y,
                Stroke::new(1.0, style.accent),
            );
            if let Some(active) = &composition.active_range {
                let start = start_column + active.start.min(end_column - start_column);
                let end = start_column + active.end.min(end_column - start_column);
                ui.painter()
                    .hline(x(start)..=x(end), y - 1.0, Stroke::new(2.0, style.accent));
            }
        }
    }
    // Text input is wanted on every frame an editable view holds focus,
    // whatever the blink shows: a frame without it ends a composition and
    // drops a tablet's keyboard. A caret scrolled or folded out of view
    // anchors the candidate window to the nearest edge of the view instead.
    if editable {
        let clip = ui.clip_rect();
        let cursor_rect = primary_caret_rect.map_or_else(
            || egui::Rect::from_min_size(clip.min, Vec2::new(1.25, style.line_height - 2.0)),
            |rect| {
                let min = rect
                    .min
                    .clamp(clip.min, (clip.max - rect.size()).max(clip.min));
                egui::Rect::from_min_size(min, rect.size())
            },
        );
        let to_global = ui
            .ctx()
            .layer_transform_to_global(ui.layer_id())
            .unwrap_or_default();
        ui.output_mut(|output| {
            output.ime = Some(egui::output::IMEOutput {
                purpose: egui::IMEPurpose::Normal,
                rect: to_global * clip,
                cursor_rect: to_global * cursor_rect,
                should_interrupt_composition: false,
            });
        });
    }
    if blinking {
        ui.ctx()
            .request_repaint_after(std::time::Duration::from_millis(250));
    }
}

/// A small mark in the view's lower right while Tab moves focus, so a
/// sighted keyboard user can tell why Tab no longer indents.
fn paint_tab_moves_focus_badge(
    ui: &Ui,
    viewport: egui::Rect,
    origin: egui::Pos2,
    style: &VirtualEditorStyle<'_>,
) {
    let text = style
        .messages
        .text(crate::workbench::localization::MessageId::EditorTabMovesFocusBadge);
    let font = FontId::proportional(style.font.size * 0.9);
    let galley = ui.fonts_mut(|fonts| fonts.layout_no_wrap(text, font, style.text_dim));
    let inset = Vec2::new(14.0, 14.0);
    let size = galley.size() + Vec2::new(12.0, 6.0);
    let bottom_right = origin + viewport.max.to_vec2() - inset;
    let rect = egui::Rect::from_min_max(bottom_right - size, bottom_right);
    let painter = ui.painter();
    painter.rect(
        rect,
        3.0,
        style.background,
        Stroke::new(1.0, style.border),
        egui::StrokeKind::Inside,
    );
    painter.galley(rect.min + Vec2::new(6.0, 3.0), galley, style.text_dim);
}

#[cfg(test)]
mod input_tests;
#[cfg(test)]
mod tests;
