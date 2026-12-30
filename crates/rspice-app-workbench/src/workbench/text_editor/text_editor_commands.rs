//! Deterministic structural editing shared by every source-language page.
//!
//! EGUI owns ordinary IME, clipboard, selection, and undo input. Commands
//! which operate on complete source lines live here so Netlist, Verilog-A
//! and TOML cannot drift into subtly different behavior.

use std::ops::Range;

use egui::{Id, Ui};

// The workbench session records which source editor a page shows.
pub use crate::workbench::state::workbench_session::ActiveSourceEditor;

use crate::workbench::framework::requests::{
    EditorViewCommand, SourceEditorRequest, StandardCommand, StructuralCommand,
};

pub mod veriloga_blocks;
pub mod veriloga_syntax;

/// Whether an editor's own history, as it was last drawn, has a step to
/// undo and one to redo, whether any of its text was selected, and whether
/// its find bar has a search, open or closed.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
struct HistorySteps {
    undo: bool,
    redo: bool,
    selection: bool,
    search: bool,
}

fn history_steps_id(editor_id: Id) -> Id {
    editor_id.with("history-steps")
}

/// Record whether the history of the editor `editor_id`, drawn this frame
/// over `model`, has a step to undo and one to redo, and whether text is
/// selected in it and it has a `search`, for the page that puts it in front.
pub(crate) fn publish_history_steps(
    ctx: &egui::Context,
    editor_id: Id,
    model: &super::text_document_model::TextDocumentModel,
    search: bool,
) {
    let steps = HistorySteps {
        undo: model.can_undo(),
        redo: model.can_redo(),
        selection: model
            .selections()
            .iter()
            .any(|selection| !selection.range().is_empty()),
        search,
    };
    ctx.data_mut(|data| data.insert_temp(history_steps_id(editor_id), steps));
}

/// Whether the editor `editor_id` had a search when it was last drawn, whose
/// matches the keys that step through them go to.
#[must_use]
pub fn has_search(ctx: &egui::Context, editor_id: Id) -> bool {
    ctx.data(|data| data.get_temp::<HistorySteps>(history_steps_id(editor_id)))
        .is_some_and(|steps| steps.search)
}

fn text_keyboard_id() -> Id {
    Id::new("workbench.text-keyboard-wanted")
}

/// Give the keyboard to the text of the page that has just come to the
/// front, as a click on its tab does. A page that draws no text at once
/// leaves the request unanswered.
pub fn request_text_keyboard(ctx: &egui::Context) {
    let pass = ctx.cumulative_pass_nr();
    ctx.data_mut(|data| data.insert_temp(text_keyboard_id(), pass));
}

/// Whether the text drawn now is the one [`request_text_keyboard`] asked
/// for: the first drawn after it, this pass or the next.
pub(super) fn take_text_keyboard(ctx: &egui::Context) -> bool {
    let now = ctx.cumulative_pass_nr();
    ctx.data_mut(|data| data.remove_temp::<u64>(text_keyboard_id()))
        .is_some_and(|asked| now <= asked + 1)
}

/// `editor` as Edit > Undo and Redo address it: with a step to undo or to
/// redo where its own history, as it was last drawn, has one or `editor`
/// already says its owner's has (a rename or a replace across files), and
/// as Cut and Copy do: with text selected where it was last drawn with some.
pub fn with_history_steps(
    ctx: &egui::Context,
    mut editor: ActiveSourceEditor,
) -> ActiveSourceEditor {
    let steps = ctx
        .data(|data| data.get_temp::<HistorySteps>(history_steps_id(editor.id)))
        .unwrap_or_default();
    editor.can_undo |= steps.undo;
    editor.can_redo |= steps.redo;
    editor.has_selection = steps.selection;
    editor
}

/// `editor` with the steps the last publication of the same editor had, for
/// a page that puts it in front before it can ask the editor. That
/// publication was settled after the editor last drew, so it is the newest
/// answer for both histories and for its selection.
pub fn with_held_history_steps(
    held: Option<ActiveSourceEditor>,
    mut editor: ActiveSourceEditor,
) -> ActiveSourceEditor {
    if let Some(held) = held.filter(|held| held.id == editor.id) {
        editor.can_undo = held.can_undo;
        editor.can_redo = held.can_redo;
        editor.has_selection = held.has_selection;
    }
    editor
}

#[derive(Debug, Clone, Default)]
struct GoToLineState {
    open: bool,
    input: String,
    /// The field has been given the caret's line. It is given it once, so a
    /// field the reader clears stays clear.
    seeded: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EditorSyntax {
    Spice,
    /// A source the engine reads as Spectre from its first line.
    Spectre,
    VerilogA,
    Toml,
}

impl EditorSyntax {
    /// Whether the language writes block comments, `/*` to `*/`.
    pub const fn writes_block_comments(self) -> bool {
        matches!(self, Self::VerilogA | Self::Spectre)
    }

    const fn comment(self) -> &'static str {
        match self {
            Self::Spice => "* ",
            Self::Spectre | Self::VerilogA => "// ",
            Self::Toml => "# ",
        }
    }
}

/// One step of indentation as a file writes it: a tab, or a run of spaces.
/// Tab, Enter, Indent, Outdent and Format document indent by the step the
/// file already uses, read from its text; a file with no indented line
/// takes four spaces.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Indentation {
    Tab,
    Spaces(u8),
}

impl Default for Indentation {
    fn default() -> Self {
        Self::Spaces(4)
    }
}

impl Indentation {
    /// The widest run of spaces read as one step.
    const WIDEST: usize = 8;

    /// The lines of a file read for its step: the first ten thousand say it
    /// as well as the hundred thousand of a model library do.
    const LINES_READ: usize = 10_000;

    /// The text of one step.
    pub fn text(self) -> &'static str {
        match self {
            Self::Tab => "\t",
            Self::Spaces(count) => &"        "[..usize::from(count).clamp(1, Self::WIDEST)],
        }
    }

    /// How many character cells one step spans on screen: a tab reaches the
    /// next tab stop.
    pub fn cells(self) -> usize {
        match self {
            Self::Tab => super::text_document_model::TAB_STOP,
            Self::Spaces(count) => usize::from(count).clamp(1, Self::WIDEST),
        }
    }

    /// The step `lines` are indented by, guessed as other editors guess it.
    /// Lines that start with a tab vote for tabs and lines that start with
    /// a space for spaces. Among spaces, each rise in indentation from one
    /// line to the next counts for its width: the width counted most often
    /// is the step, two before four before six before eight before three,
    /// five and seven where counts are equal, and two over four when two is
    /// counted at least half as often. Blank lines, the inside of a block
    /// comment and a line a backslash continues say nothing, as a rise of
    /// one space does (a line lined up under the one it continues). A file
    /// with no rise takes four spaces. Only the first [`Self::LINES_READ`]
    /// lines are read.
    pub fn of_lines(lines: impl IntoIterator<Item = impl AsRef<str>>) -> Self {
        let (mut tabs, mut spaced) = (0usize, 0usize);
        let mut rises = [0usize; Self::WIDEST + 1];
        let mut previous = 0usize;
        let (mut in_comment, mut continued) = (false, false);
        for line in lines.into_iter().take(Self::LINES_READ) {
            let text = line.as_ref().trim_end_matches(['\n', '\r']);
            let (was_in_comment, was_continued) = (in_comment, continued);
            in_comment = in_block_comment_after(text, in_comment);
            continued = text.trim_end().ends_with('\\');
            if was_in_comment || was_continued || text.trim_start().is_empty() {
                continue;
            }
            if text.starts_with('\t') {
                tabs += 1;
                continue;
            }
            let width = text.len() - text.trim_start_matches(' ').len();
            if text[width..].starts_with('\t') {
                continue;
            }
            if width > 0 {
                spaced += 1;
            }
            if let Some(rise) = width
                .checked_sub(previous)
                .filter(|rise| (2..=Self::WIDEST).contains(rise))
            {
                rises[rise] += 1;
            }
            previous = width;
        }
        if tabs > spaced {
            return Self::Tab;
        }
        let (mut step, mut counted) = (4, 0);
        for candidate in [2, 4, 6, 8, 3, 5, 7] {
            if rises[candidate] > counted {
                (step, counted) = (candidate, rises[candidate]);
            }
        }
        if step == 4 && rises[2] > 0 && 2 * rises[2] >= rises[4] {
            step = 2;
        }
        Self::Spaces(u8::try_from(step).unwrap_or(4))
    }
}

/// Whether a block comment is still open at the end of `text`, a line
/// that starts inside one when `inside`. A line comment closes nothing and
/// opens nothing.
fn in_block_comment_after(text: &str, mut inside: bool) -> bool {
    let mut rest = text;
    loop {
        if inside {
            let Some(close) = rest.find("*/") else {
                return true;
            };
            inside = false;
            rest = &rest[close + 2..];
        } else {
            let Some(open) = rest.find("/*") else {
                return false;
            };
            if rest
                .find("//")
                .is_some_and(|line_comment| line_comment < open)
            {
                return false;
            }
            inside = true;
            rest = &rest[open + 2..];
        }
    }
}

pub fn queue_structural_command(
    context: &egui::Context,
    editor_id: Id,
    command: StructuralCommand,
) {
    context.data_mut(|data| {
        data.insert_temp(editor_id.with("pending-structural-command"), command);
    });
}

pub(crate) fn take_queued_structural_command(
    context: &egui::Context,
    editor_id: Id,
) -> Option<StructuralCommand> {
    context.data_mut(|data| {
        data.remove_temp::<StructuralCommand>(editor_id.with("pending-structural-command"))
    })
}

fn queue_view_command(context: &egui::Context, editor_id: Id, command: EditorViewCommand) {
    context.data_mut(|data| {
        data.insert_temp(editor_id.with("pending-editor-view-command"), command);
    });
}

pub(crate) fn take_queued_view_command(
    context: &egui::Context,
    editor_id: Id,
) -> Option<EditorViewCommand> {
    context.data_mut(|data| {
        data.remove_temp::<EditorViewCommand>(editor_id.with("pending-editor-view-command"))
    })
}

fn queue_standard_command(context: &egui::Context, editor_id: Id, command: StandardCommand) {
    context.data_mut(|data| {
        data.insert_temp(editor_id.with("pending-standard-command"), command);
    });
}

pub(crate) fn take_queued_standard_command(
    context: &egui::Context,
    editor_id: Id,
) -> Option<StandardCommand> {
    context.data_mut(|data| {
        data.remove_temp::<StandardCommand>(editor_id.with("pending-standard-command"))
    })
}

/// Hand `request` to the editor `editor_id`, which applies it the next time
/// it is drawn.
pub fn queue_source_editor_request(
    context: &egui::Context,
    editor_id: Id,
    request: SourceEditorRequest,
) {
    match request {
        SourceEditorRequest::Standard(command) => {
            queue_standard_command(context, editor_id, command);
        }
        SourceEditorRequest::Structural(command) => {
            queue_structural_command(context, editor_id, command);
        }
        SourceEditorRequest::View(command) => queue_view_command(context, editor_id, command),
        SourceEditorRequest::GoToLine => queue_go_to_line(context, editor_id),
        SourceEditorRequest::FormatDocument => queue_format_document(context, editor_id),
        SourceEditorRequest::RevealLine(line) => queue_reveal_line(context, editor_id, line),
        SourceEditorRequest::Find { replace } => {
            super::virtual_text_editor::queue_find_bar(context, editor_id, replace);
        }
        SourceEditorRequest::FindStep { forward } => {
            super::virtual_text_editor::queue_find_step(context, editor_id, forward);
        }
    }
    context.request_repaint();
}

pub(crate) fn queue_go_to_line(context: &egui::Context, editor_id: Id) {
    let state_id = editor_id.with("go-to-line-state");
    let mut state = context
        .data_mut(|data| data.get_temp::<GoToLineState>(state_id))
        .unwrap_or_default();
    state.open = true;
    state.seeded = false;
    context.data_mut(|data| data.insert_temp(state_id, state));
}

/// Ask the editor to place its caret at an exact character index next frame.
///
/// A completion splices into the document buffer, so the edit reaches the
/// editor the same way typing does — through the source it synchronizes
/// against. The caret cannot be moved directly for the same reason, hence a
/// request that is applied after that synchronization rather than before it.
pub fn queue_caret_char_index(context: &egui::Context, editor_id: Id, char_index: usize) {
    context.data_mut(|data| data.insert_temp(editor_id.with("caret-char-index"), char_index));
}

pub(crate) fn take_queued_caret_char_index(
    context: &egui::Context,
    editor_id: Id,
) -> Option<usize> {
    context.data_mut(|data| data.remove_temp::<usize>(editor_id.with("caret-char-index")))
}

/// Ask the source editor `editor_id` to replace a stretch of its text, in
/// characters, as one undoable edit the next time it is drawn, leaving the
/// caret after the new text.
pub fn queue_text_replacement(
    context: &egui::Context,
    editor_id: Id,
    range: std::ops::Range<usize>,
    text: String,
) {
    context.data_mut(|data| data.insert_temp(editor_id.with("text-replacement"), (range, text)));
}

pub(crate) fn take_queued_text_replacement(
    context: &egui::Context,
    editor_id: Id,
) -> Option<(std::ops::Range<usize>, String)> {
    context.data_mut(|data| data.remove_temp(editor_id.with("text-replacement")))
}

/// Ask the source editor `editor_id` to put its caret at a one-based line
/// and column next frame and bring it into view: left where it is when
/// already on screen, centred when it is not. Out-of-range positions clamp
/// to the document, and a folded line unfolds. Go to line, a revealed line
/// and a jump to a diagnostic all land through here.
pub fn queue_caret_position(
    context: &egui::Context,
    editor_id: Id,
    one_based_line: usize,
    one_based_column: usize,
) {
    context.data_mut(|data| {
        data.insert_temp(
            editor_id.with("caret-position"),
            (one_based_line.max(1), one_based_column.max(1)),
        );
    });
    context.request_repaint();
}

pub(crate) fn take_queued_caret_position(
    context: &egui::Context,
    editor_id: Id,
) -> Option<(usize, usize)> {
    context.data_mut(|data| data.remove_temp::<(usize, usize)>(editor_id.with("caret-position")))
}

/// Record the zero-based line of a source editor's primary caret, so Go to
/// line proposes where the reader is.
pub(crate) fn publish_caret_line(context: &egui::Context, editor_id: Id, line: usize) {
    context.data_mut(|data| data.insert_temp(editor_id.with("caret-line"), line));
}

/// Where a source editor's primary caret stands: its zero-based line and
/// character column, and how many characters its selection holds.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct CaretPlace {
    pub line: usize,
    pub column: usize,
    pub selected: usize,
}

/// Record where a source editor's primary caret stands as it draws, for the
/// status bar to read.
pub(crate) fn publish_caret_place(context: &egui::Context, editor_id: Id, place: CaretPlace) {
    context.data_mut(|data| data.insert_temp(editor_id.with("caret-place"), place));
}

/// Where the caret of the source editor `editor_id` stood when it last drew;
/// `None` before it has drawn.
pub fn caret_place(context: &egui::Context, editor_id: Id) -> Option<CaretPlace> {
    context.data(|data| data.get_temp(editor_id.with("caret-place")))
}

pub fn queue_format_document(context: &egui::Context, editor_id: Id) {
    context.data_mut(|data| {
        data.insert_temp(editor_id.with("format-document"), true);
    });
}

pub fn take_format_document_request(ui: &Ui, editor_id: Id) -> bool {
    ui.ctx()
        .data_mut(|data| data.remove_temp::<bool>(editor_id.with("format-document")))
        .unwrap_or(false)
}

pub fn queue_reveal_line(context: &egui::Context, editor_id: Id, line: usize) {
    context.data_mut(|data| {
        data.insert_temp(editor_id.with("reveal-line"), line.max(1));
    });
    context.request_repaint();
}

/// How many lines `source` shows: a text that ends in a line break ends in
/// an empty line.
pub fn line_count_of(source: &str) -> usize {
    source.lines().count().max(1) + usize::from(source.ends_with('\n'))
}

/// Take the line a reveal asked for, within the `line_count` lines the text
/// shows, and send the caret there. The lines are counted only when a reveal
/// was asked for.
pub fn take_reveal_line(
    ui: &Ui,
    editor_id: Id,
    line_count: impl FnOnce() -> usize,
) -> Option<usize> {
    let line = ui
        .ctx()
        .data_mut(|data| data.remove_temp::<usize>(editor_id.with("reveal-line")))?;
    let line = line.clamp(1, line_count());
    go_to_line_start(ui.ctx(), editor_id, line);
    Some(line)
}

/// Go to line: a small bar over the top of the editor `ui` is about to
/// draw, not a dialog, so the text stays in reach. It holds the line to go
/// to, seeded with the caret's, what the document's lines run to, and Go.
/// Enter goes; Escape, or a click anywhere else, closes it. Returns the line
/// gone to.
pub fn show_go_to_line(
    ui: &Ui,
    editor_id: Id,
    line_count: impl FnOnce() -> usize,
    messages: crate::workbench::localization::MessageCatalog,
) -> Option<usize> {
    use crate::ui::tokens::Tokens;
    use crate::ui::widgets::{Button, compact_height};
    use crate::workbench::localization::MessageId;

    let state_id = editor_id.with("go-to-line-state");
    let mut state = ui
        .ctx()
        .data_mut(|data| data.get_temp::<GoToLineState>(state_id))
        .unwrap_or_default();
    if !state.open {
        return None;
    }
    let line_count = line_count();
    let input_id = editor_id.with("go-to-line-input");
    let first_frame = !state.seeded;
    if first_frame {
        state.input = current_one_based_line(ui.ctx(), editor_id, line_count).to_string();
        state.seeded = true;
    }
    let target = state
        .input
        .trim()
        .parse::<usize>()
        .ok()
        .filter(|line| (1..=line_count).contains(line));
    let lines = line_count.to_string();
    let count = [("count", lines.as_str())];
    let tokens = Tokens::get(ui.ctx());
    let colors = tokens.color;
    let control = compact_height(&tokens.metrics);
    let (said, tone) = if target.is_some() {
        (
            messages.format(MessageId::EditorGoToLineRange, &count),
            colors.text_dim,
        )
    } else {
        (
            messages.format(MessageId::EditorGoToLineRefusal, &count),
            colors.err,
        )
    };
    let editor = ui.available_rect_before_wrap();
    let (mut go, mut close) = (false, false);
    egui::Area::new(editor_id.with("go-to-line"))
        .order(egui::Order::Foreground)
        .pivot(egui::Align2::CENTER_TOP)
        .fixed_pos(egui::pos2(editor.center().x, editor.top() + 6.0))
        .show(ui.ctx(), |ui| {
            egui::Frame::NONE
                .fill(colors.bg_elevated)
                .stroke(egui::Stroke::new(1.0, colors.border_strong))
                .corner_radius(3.0)
                .inner_margin(egui::Margin::symmetric(8, 4))
                .shadow(egui::epaint::Shadow {
                    offset: [0, 4],
                    blur: 16,
                    spread: 0,
                    color: egui::Color32::from_black_alpha(96),
                })
                .show(ui, |ui| {
                    ui.horizontal(|ui| {
                        ui.spacing_mut().item_spacing.x = 6.0;
                        ui.spacing_mut().interact_size.y = control;
                        ui.add(
                            egui::Label::new(messages.text(MessageId::EditorGoToLineTitle))
                                .selectable(false),
                        );
                        let field = ui.add_sized(
                            egui::vec2(64.0, control),
                            egui::TextEdit::singleline(&mut state.input)
                                .id(input_id)
                                .vertical_align(egui::Align::Center)
                                .margin(egui::Margin::symmetric(6, 2)),
                        );
                        if first_frame {
                            field.request_focus();
                            let mut edit = egui::text_edit::TextEditState::load(ui.ctx(), input_id)
                                .unwrap_or_default();
                            edit.cursor
                                .set_char_range(Some(egui::text::CCursorRange::two(
                                    egui::text::CCursor::new(0),
                                    egui::text::CCursor::new(state.input.chars().count()),
                                )));
                            edit.store(ui.ctx(), input_id);
                        }
                        if field.lost_focus() {
                            let (enter, escape) = ui.input(|input| {
                                (
                                    input.key_pressed(egui::Key::Enter),
                                    input.key_pressed(egui::Key::Escape),
                                )
                            });
                            if enter && target.is_some() {
                                go = true;
                            } else if enter {
                                field.request_focus();
                            } else if escape
                                || !ui.ctx().memory(|memory| memory.focused().is_some())
                            {
                                close = true;
                            }
                        }
                        ui.add(
                            egui::Label::new(egui::RichText::new(said).color(tone))
                                .selectable(false),
                        );
                        let label = messages.text(MessageId::EditorGoToLineGo);
                        if Button::new(&label)
                            .compact()
                            .enabled(target.is_some())
                            .show(ui)
                            .clicked()
                        {
                            go = true;
                        }
                    });
                });
        });
    match target.filter(|_| go) {
        Some(line) => {
            ui.ctx().data_mut(|data| {
                data.remove_temp::<GoToLineState>(state_id);
            });
            go_to_line_start(ui.ctx(), editor_id, line);
            Some(line)
        }
        None if close => {
            ui.ctx().data_mut(|data| {
                data.remove_temp::<GoToLineState>(state_id);
            });
            ui.ctx()
                .memory_mut(|memory| memory.request_focus(editor_id));
            None
        }
        None => {
            ui.ctx().data_mut(|data| data.insert_temp(state_id, state));
            None
        }
    }
}

/// Put the editor's caret at the start of a one-based line, in view, and give
/// it the keyboard.
fn go_to_line_start(context: &egui::Context, editor_id: Id, one_based_line: usize) {
    queue_caret_position(context, editor_id, one_based_line, 1);
    context.memory_mut(|memory| memory.request_focus(editor_id));
}

/// The one-based line the editor's caret is on, as it last drew it; the first
/// line before it has drawn.
fn current_one_based_line(context: &egui::Context, editor_id: Id, line_count: usize) -> usize {
    context
        .data(|data| data.get_temp::<usize>(editor_id.with("caret-line")))
        .map_or(1, |line| (line + 1).min(line_count))
}

/// Carry out `command` on `lines`, the bytes of whole lines of `source`, and
/// say whether it changed them.
pub(crate) fn apply_structural_command(
    source: &mut String,
    lines: Range<usize>,
    syntax: EditorSyntax,
    indentation: Indentation,
    command: StructuralCommand,
) -> bool {
    match command {
        StructuralCommand::Indent => indent(source, lines, indentation.text()),
        StructuralCommand::Outdent => outdent(source, lines, indentation.text()),
        StructuralCommand::ToggleComment => toggle_comment(source, lines, syntax.comment()),
        StructuralCommand::DuplicateLine => duplicate_lines(source, lines),
        StructuralCommand::DeleteLine => {
            source.replace_range(lines, "");
            true
        }
        StructuralCommand::MoveLineUp => move_lines_up(source, lines),
        StructuralCommand::MoveLineDown => move_lines_down(source, lines),
        // The editor's pair finder moves the caret, and its block comment
        // wraps characters: no line changes here.
        StructuralCommand::MatchBracket | StructuralCommand::ToggleBlockComment => false,
    }
}

/// Indent `lines`. Among several, a blank one stays as it is: indentation
/// alone on a line is only trailing space.
fn indent(source: &mut String, lines: Range<usize>, indentation: &str) -> bool {
    let block = &source[lines.clone()];
    let rows = block.split_inclusive('\n').collect::<Vec<_>>();
    let mut replacement = String::with_capacity(block.len() + rows.len() * indentation.len());
    for row in &rows {
        if rows.len() == 1 || !row.trim().is_empty() {
            replacement.push_str(indentation);
        }
        replacement.push_str(row);
    }
    if block.is_empty() {
        replacement.push_str(indentation);
    }
    let changed = replacement.len() != block.len();
    source.replace_range(lines, &replacement);
    changed
}

fn outdent(source: &mut String, lines: Range<usize>, indentation: &str) -> bool {
    let block = &source[lines.clone()];
    let replacement = block
        .split_inclusive('\n')
        .map(|line| &line[removable_indent(line, indentation.len())..])
        .collect::<String>();
    let changed = replacement.len() != block.len();
    source.replace_range(lines, &replacement);
    changed
}

fn removable_indent(line: &str, width: usize) -> usize {
    if line.starts_with('\t') {
        1
    } else {
        line.bytes()
            .take(width)
            .take_while(|byte| *byte == b' ')
            .count()
    }
}

fn toggle_comment(source: &mut String, lines: Range<usize>, comment: &str) -> bool {
    let block = &source[lines.clone()];
    let rows = block.split_inclusive('\n').collect::<Vec<_>>();
    let uncomment = rows
        .iter()
        .filter(|line| !line.trim().is_empty())
        .all(|line| line[leading_blanks(line)..].starts_with(comment.trim_end()));
    let mut replacement = String::with_capacity(block.len() + rows.len() * comment.len());
    for line in rows {
        if line.trim().is_empty() {
            replacement.push_str(line);
            continue;
        }
        let (indent, text) = line.split_at(leading_blanks(line));
        replacement.push_str(indent);
        if uncomment {
            let marker = if text.starts_with(comment) {
                comment.len()
            } else {
                comment.trim_end().len()
            };
            replacement.push_str(&text[marker..]);
        } else {
            replacement.push_str(comment);
            replacement.push_str(text);
        }
    }
    let changed = replacement.len() != block.len();
    source.replace_range(lines, &replacement);
    changed
}

/// How many spaces and tabs `line` begins with: where its comment mark goes.
pub(crate) fn leading_blanks(line: &str) -> usize {
    line.len() - line.trim_start_matches([' ', '\t']).len()
}

fn duplicate_lines(source: &mut String, lines: Range<usize>) -> bool {
    let mut copy = source[lines.clone()].to_owned();
    if !copy.ends_with('\n') {
        copy.insert(0, '\n');
    }
    source.insert_str(lines.end, &copy);
    true
}

/// Moving lines swaps the block with the line beside it, and both keep a line
/// ending. When one of them is the file's unterminated last line, the other's
/// ending goes between them and whichever ends up last has none, so the file
/// still ends (or does not end) with a newline as before. The empty line after
/// a final newline does not move: moving it would change that.
fn move_lines_up(source: &mut String, lines: Range<usize>) -> bool {
    if lines.start == 0 || lines.is_empty() {
        return false;
    }
    let previous_start = source[..lines.start - 1]
        .rfind('\n')
        .map_or(0, |newline| newline + 1);
    let previous = &source[previous_start..lines.start];
    let block = &source[lines.clone()];
    let (block_text, block_ending) = split_line_ending(block);
    let moved = if block_ending.is_empty() {
        let (previous_text, previous_ending) = split_line_ending(previous);
        format!("{block_text}{previous_ending}{previous_text}")
    } else {
        format!("{block}{previous}")
    };
    source.replace_range(previous_start..lines.end, &moved);
    true
}

fn move_lines_down(source: &mut String, lines: Range<usize>) -> bool {
    if lines.end >= source.len() {
        return false;
    }
    let next_end = source[lines.end..]
        .find('\n')
        .map_or(source.len(), |relative| lines.end + relative + 1);
    let block = &source[lines.clone()];
    let next = &source[lines.end..next_end];
    let (next_text, next_ending) = split_line_ending(next);
    let moved = if next_ending.is_empty() {
        let (block_text, block_ending) = split_line_ending(block);
        format!("{next_text}{block_ending}{block_text}")
    } else {
        format!("{next}{block}")
    };
    source.replace_range(lines.start..next_end, &moved);
    true
}

/// A line's text and its ending: `\r\n`, `\n`, or nothing for the
/// unterminated last line.
fn split_line_ending(line: &str) -> (&str, &str) {
    let text = line
        .strip_suffix('\n')
        .map_or(line, |rest| rest.strip_suffix('\r').unwrap_or(rest));
    line.split_at(text.len())
}

#[cfg(test)]
mod tests {
    use super::*;
    use egui::{Key, Modifiers};
    use rspice_ui_kit::raster::HeadlessContext as _;

    /// Carry out `command` on every line of `source`.
    fn on_every_line(
        source: &mut String,
        syntax: EditorSyntax,
        indentation: Indentation,
        command: StructuralCommand,
    ) {
        let lines = 0..source.len();
        assert!(apply_structural_command(
            source,
            lines,
            syntax,
            indentation,
            command
        ));
    }

    #[test]
    fn indent_outdent_and_comment_act_on_every_line_and_back() {
        let mut source = "α = 1\nβ = 2\n".to_owned();
        for (command, after) in [
            (StructuralCommand::Indent, "    α = 1\n    β = 2\n"),
            (
                StructuralCommand::ToggleComment,
                "    # α = 1\n    # β = 2\n",
            ),
            (StructuralCommand::ToggleComment, "    α = 1\n    β = 2\n"),
            (StructuralCommand::Outdent, "α = 1\nβ = 2\n"),
        ] {
            on_every_line(
                &mut source,
                EditorSyntax::Toml,
                Indentation::default(),
                command,
            );
            assert_eq!(source, after);
        }
    }

    #[test]
    fn the_indentation_step_is_read_from_the_file() {
        let read = |text: &str| Indentation::of_lines(text.lines());
        // A long file is read as far as its first ten thousand lines.
        let mut lines_read = 0;
        let long = std::iter::repeat_n("  a;", 5)
            .chain(std::iter::repeat_n("", 100_000))
            .inspect(|_| lines_read += 1);
        assert_eq!(Indentation::of_lines(long), Indentation::Spaces(2));
        assert_eq!(lines_read, 10_000);
        assert_eq!(read(""), Indentation::Spaces(4));
        assert_eq!(
            read("module m;\nreal x;\nendmodule\n"),
            Indentation::Spaces(4)
        );
        assert_eq!(
            read("module m;\n  real x;\n  analog begin\n    x = 1;\n\n  end\nendmodule\n"),
            Indentation::Spaces(2)
        );
        assert_eq!(
            read(
                "module m(a,\n         b);\n    real x;\n    analog begin\n        x = 1;\n    end\nendmodule\n"
            ),
            Indentation::Spaces(4)
        );
        assert_eq!(
            read("module m;\n\treal x;\n\tanalog begin\n\t\tx = 1;\n    // aside\n\tend\n"),
            Indentation::Tab
        );
        assert_eq!(
            read("module m;\n/* keep\n     this\n*/\n`define X(a) \\\n   a + 1\nendmodule\n"),
            Indentation::Spaces(4),
            "a block comment and a continued line say nothing"
        );
        assert_eq!(
            read("a\n    b\n  c\n      d\n  e\n      f\ng\n  h\ni\n  j\n"),
            Indentation::Spaces(2),
            "two counted half as often as four"
        );
        assert_eq!(Indentation::Tab.text(), "\t");
        assert_eq!(Indentation::Spaces(2).text(), "  ");
        assert_eq!(Indentation::Spaces(2).cells(), 2);
    }

    #[test]
    fn indent_and_outdent_use_the_files_step() {
        let mut source = "a\n\tb\n".to_owned();
        on_every_line(
            &mut source,
            EditorSyntax::VerilogA,
            Indentation::Tab,
            StructuralCommand::Indent,
        );
        assert_eq!(source, "\ta\n\t\tb\n");
        let mut source = "    a\n".to_owned();
        on_every_line(
            &mut source,
            EditorSyntax::VerilogA,
            Indentation::Spaces(2),
            StructuralCommand::Outdent,
        );
        assert_eq!(source, "  a\n");
    }

    #[test]
    fn spice_comments_begin_after_existing_indentation() {
        let mut source = "  R1 in out 1k\n".to_owned();
        on_every_line(
            &mut source,
            EditorSyntax::Spice,
            Indentation::default(),
            StructuralCommand::ToggleComment,
        );
        assert_eq!(source, "  * R1 in out 1k\n");
    }

    fn english() -> crate::workbench::localization::MessageCatalog {
        crate::workbench::localization::MessageCatalog::new(
            crate::workbench::localization::UiTextLocale::EnglishUnitedStates,
        )
    }

    /// Go to line opens over the top of its editor, centred on it, and
    /// leaves the rest of the window working; Enter goes.
    #[test]
    fn go_to_line_opens_over_its_editor_and_enter_accepts() {
        let context = egui::Context::default();
        crate::ui::Theme::default().apply(&context);
        let screen = egui::Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(1440.0, 900.0));
        let input = |events: Vec<egui::Event>| egui::RawInput {
            screen_rect: Some(screen),
            events,
            ..Default::default()
        };
        let editor_id = Id::new("go-to-line-test");
        let source = "one\ntwo\nthree\nfour\n";
        queue_go_to_line(&context, editor_id);
        let mut accepted = None;
        for _ in 0..3 {
            let _ = context.run_headless(input(Vec::new()), |ui| {
                accepted = show_go_to_line(ui, editor_id, || line_count_of(source), english());
            });
        }
        assert_eq!(accepted, None, "nothing is accepted before Enter");
        let field = context
            .read_response(editor_id.with("go-to-line-input"))
            .expect("the Line field is on screen")
            .rect;
        assert!(
            field.top() < 80.0 && (field.center().x - screen.center().x).abs() < 40.0,
            "the field sits at the top of the editor, across its middle: {field:?}"
        );

        let state_id = editor_id.with("go-to-line-state");
        context.data_mut(|data| {
            let state = data.get_temp_mut_or_default::<GoToLineState>(state_id);
            state.input = "3".to_owned();
        });
        let enter = egui::Event::Key {
            key: Key::Enter,
            physical_key: None,
            pressed: true,
            repeat: false,
            modifiers: Modifiers::NONE,
        };
        let _ = context.run_headless(input(vec![enter]), |ui| {
            accepted = show_go_to_line(ui, editor_id, || line_count_of(source), english());
        });
        assert_eq!(accepted, Some(3));
    }
}
