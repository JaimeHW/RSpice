//! What a session keeps of an editor's view of its document: its carets
//! and selections, what is folded, how far it is scrolled and what its find
//! bar searches for. A view taken from one launch is handed back to the
//! editor on the next, which shows the document as it was left.

use egui::Vec2;
use serde::{Deserialize, Serialize};

use super::super::text_document_model::TextSelection;
use super::VirtualEditorSession;
use super::find_bar::FindView;

/// An editor's view of its document, as a session keeps it.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct EditorView {
    /// Each selection as its anchor and its caret, in characters; the last
    /// is the primary one.
    selections: Vec<(usize, usize)>,
    /// Each folded stretch, as its first line and the line after it.
    folds: Vec<(usize, usize)>,
    /// How far the text is scrolled, across and down, in points.
    scroll: [f32; 2],
    find: FindView,
}

impl EditorView {
    /// The view `session` shows, scrolled by `scroll`.
    pub(super) fn of(session: &VirtualEditorSession, scroll: Vec2) -> Self {
        Self {
            selections: session
                .model
                .selections()
                .iter()
                .map(|selection| (selection.anchor, selection.cursor))
                .collect(),
            folds: session
                .model
                .folds()
                .iter()
                .map(|fold| (fold.start_line, fold.end_line))
                .collect(),
            scroll: [scroll.x, scroll.y],
            find: session.find.view(),
        }
    }

    /// Show this view in `session`, whose text is already the document's.
    /// What no longer fits the text, a caret past its end or a fold past its
    /// last line, is brought inside it or left out.
    pub(super) fn apply(self, session: &mut VirtualEditorSession, editable: bool) {
        session.model.unfold_all();
        for (start, end) in self.folds {
            session.model.fold_lines(start, end);
        }
        if !self.selections.is_empty() {
            session.model.set_selections(
                self.selections
                    .into_iter()
                    .map(|(anchor, cursor)| TextSelection { anchor, cursor })
                    .collect(),
            );
        }
        session.find.restore(self.find, editable);
        session.restore_scroll = Some(Vec2::new(self.scroll[0], self.scroll[1]));
    }

    /// The primary caret, in characters.
    #[must_use]
    pub fn caret(&self) -> Option<usize> {
        self.selections.last().map(|(_, cursor)| *cursor)
    }

    /// How far the text is scrolled down, in points.
    #[must_use]
    pub fn scrolled_down(&self) -> f32 {
        self.scroll[1]
    }

    /// How many stretches are folded.
    #[must_use]
    pub fn folded(&self) -> usize {
        self.folds.len()
    }

    /// What the find bar searches for, while it is open.
    #[must_use]
    pub fn searching_for(&self) -> Option<&str> {
        self.find.open.then_some(self.find.query.as_str())
    }
}

fn queued_view_id(editor_id: egui::Id) -> egui::Id {
    editor_id.with("restored-view")
}

/// Show `view` in the editor `editor_id` the next time it is drawn.
pub fn queue_view(context: &egui::Context, editor_id: egui::Id, view: EditorView) {
    context.data_mut(|data| data.insert_temp(queued_view_id(editor_id), view));
}

/// The view the editor `editor_id` was asked to show, taken once.
pub(super) fn take_queued_view(context: &egui::Context, editor_id: egui::Id) -> Option<EditorView> {
    context.data_mut(|data| data.remove_temp::<EditorView>(queued_view_id(editor_id)))
}

/// Where an editor is in its text, in lines counted from zero.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct ShownLines {
    /// The topmost one on screen.
    pub top: usize,
    /// The one with the caret.
    pub caret: usize,
}

fn shown_lines_id(editor_id: egui::Id) -> egui::Id {
    editor_id.with("shown-lines")
}

/// Where the editor `editor_id` was in its text when it was last drawn.
#[must_use]
pub fn shown_lines(context: &egui::Context, editor_id: egui::Id) -> Option<ShownLines> {
    context.data(|data| data.get_temp(shown_lines_id(editor_id)))
}

pub(super) fn keep_shown_lines(
    context: &egui::Context,
    editor_id: egui::Id,
    session: &VirtualEditorSession,
    scrolled: f32,
    line_height: f32,
) {
    let row = (scrolled / line_height).round().max(0.0) as usize;
    let top = session.rows.span(&session.model, row);
    let caret = session.model.selections().last();
    let lines = ShownLines {
        top: top.map_or(0, |span| span.line),
        caret: caret.map_or(0, |at| session.model.line_column_for_char(at.cursor).0),
    };
    context.data_mut(|data| data.insert_temp(shown_lines_id(editor_id), lines));
}

/// Scroll the editor `editor_id` until `line`, counted from zero, is the
/// topmost one, the next time it is drawn. Its caret stays where it is.
pub fn queue_top_line(context: &egui::Context, editor_id: egui::Id, line: usize) {
    context.data_mut(|data| data.insert_temp(editor_id.with("top-line"), line));
}

/// How far to scroll for the line that was asked for, taken once.
pub(super) fn take_top_line(
    context: &egui::Context,
    editor_id: egui::Id,
    session: &VirtualEditorSession,
    line_height: f32,
) -> Option<Vec2> {
    let line = context.data_mut(|data| data.remove_temp::<usize>(editor_id.with("top-line")))?;
    let line = line.min(session.model.line_count().saturating_sub(1));
    let visible = session.model.projected_visible_row_for_logical_line(line)?;
    let row = session.rows.first_row_of(visible);
    Some(Vec2::new(0.0, row as f32 * line_height))
}
