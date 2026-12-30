//! The find bar over a source editor. One row holds the search, the match
//! case, whole word, regular expression and find in selection toggles,
//! where the selected match stands among them ("3 of 17"), Previous, Next,
//! Find in all files where the owner can search its other files, and Close;
//! where the text may change, a second row holds the replacement, Replace
//! and Replace all. Every match is marked in the text and on the scroll
//! bar, and the stretch a find in selection searches is shaded.

use std::ops::Range;

use egui::{Align, Color32, Id, Key, Layout, Sense, Stroke, Ui, UiBuilder, Vec2};

use super::super::text_document_model::{TextDocumentModel, TextSelection};
use super::{VirtualEditorSession, VirtualEditorStyle};
pub use crate::state::FindOptions;
use crate::state::{
    FindError, find_all_in_source_bounded, replace_source_ranges, replacement_refusal,
};
use crate::ui::tokens::Tokens;
use crate::ui::widgets::{Button, compact_height};
use crate::workbench::app_state::session::shortcuts::report_escape_owner;
use crate::workbench::design_system::{WorkbenchIcon, icon_button};
use crate::workbench::localization::MessageId;

/// Air around the bar's controls, above and below and at its ends.
const BAR_PADDING: f32 = 3.0;
/// Room between the bar's controls.
const BAR_GAP: f32 = 4.0;
/// The search and replacement fields' width, at most; a narrow editor
/// gives them less.
const FIELD_WIDTH: f32 = 260.0;
/// How much of the accent the fill of a match other than the selected one
/// keeps.
const MATCH_FILL: f32 = 0.22;
/// How strongly the stretch a find in selection searches is shaded, as a
/// share of the selection's own wash.
const SCOPE_FILL: f32 = 0.45;
/// The scroll bar's marks: their width in from the editor's right edge,
/// their height, and the least room between two before the second is
/// left out.
const TICK_WIDTH: f32 = 4.0;
const TICK_HEIGHT: f32 = 3.0;
const TICK_SPACING: f32 = 1.0;
/// The longest selection Find takes as its search when it opens.
const SEEDED_QUERY_LIMIT: usize = 256;

/// The replacement field of the find bar over the editor `editor_id`.
fn replacement_field_id(editor_id: Id) -> Id {
    editor_id.with("find-bar-replacement")
}

/// What the bar keeps between frames. Closed, it keeps its search and
/// options for the next time it opens.
#[derive(Clone, Debug, Default)]
pub(super) struct FindBar {
    pub(super) open: bool,
    replacing: bool,
    query: String,
    replacement: String,
    match_case: bool,
    whole_word: bool,
    regular_expression: bool,
    /// The search field takes the keyboard on the next frame.
    focus_query: bool,
    /// The search as it was last typed, while the text still shows it.
    typed: Option<Typed>,
    /// Find in selection: the search is held to this stretch of the text.
    scope: Option<Scope>,
    /// Find in all files was pressed: the owner lists the matches in each
    /// of its files.
    files_request: Option<FindInFiles>,
    found: Found,
    /// How many matches Replace all just replaced, and the revision of the
    /// text it left, until the search moves on or the text changes.
    replaced: Option<(u64, usize)>,
    /// The group the replacement names that the expression lacks, for the
    /// search, the options and the replacement it was looked for with.
    group: Option<(String, FindOptions, String, Option<String>)>,
}

/// A search being typed: where in the text at `revision` it looks from, and
/// what it selected there.
#[derive(Clone, Debug)]
struct Typed {
    from: usize,
    shown: Range<usize>,
    revision: u64,
}

/// A search the owner of the editor runs over every file it holds, asked
/// for from the find bar.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FindInFiles {
    pub query: String,
    pub options: FindOptions,
}

/// The stretch of text a find in selection searches, as characters of the
/// text at `revision`, which is kept to follow the edits made since.
#[derive(Clone, Debug)]
struct Scope {
    range: Range<usize>,
    revision: u64,
    text: ropey::Rope,
}

impl Scope {
    /// The primary selection, or with nothing selected the caret's line.
    fn of_selection(model: &TextDocumentModel) -> Self {
        let selected = model
            .selections()
            .last()
            .map_or(0..0, |selection| selection.range());
        let range = if selected.is_empty() {
            let line = model.line_column_for_char(selected.start).0;
            model.line_content_char_range(line).unwrap_or(selected)
        } else {
            selected
        };
        Self {
            range,
            revision: model.revision(),
            text: model.rope().clone(),
        }
    }

    /// Move the stretch through the edits made since it was taken: text
    /// put in or taken out before it shifts it, and an edit that reaches
    /// into it, or puts text in at its end, takes the edit in.
    fn follow(&mut self, model: &TextDocumentModel) {
        if model.revision() == self.revision {
            return;
        }
        let (old, new) = (&self.text, model.rope());
        let (old_length, new_length) = (old.len_chars(), new.len_chars());
        let prefix = old
            .chars()
            .zip(new.chars())
            .take_while(|(was, is)| was == is)
            .count();
        let suffix = old
            .chars_at(old_length)
            .reversed()
            .zip(new.chars_at(new_length).reversed())
            .take(old_length.min(new_length) - prefix)
            .take_while(|(was, is)| was == is)
            .count();
        let (old_end, new_end) = (old_length - suffix, new_length - suffix);
        let start = self.range.start;
        let end = self.range.end;
        let start = if start <= prefix {
            start
        } else if start >= old_end {
            start - old_end + new_end
        } else {
            new_end
        };
        let end = if end < prefix {
            end
        } else if end >= old_end && end > prefix {
            end - old_end + new_end
        } else {
            new_end
        };
        self.range = start..end.max(start);
        self.revision = model.revision();
        self.text = new.clone();
    }
}

/// What a session keeps of the bar: the search and the replacement, whether
/// it shows its replace row, and the options. The next launch starts with
/// the bar closed, and its search is there for the keys that step through
/// the matches and for Find.
#[derive(Clone, Debug, Default, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(default)]
pub(super) struct FindView {
    replacing: bool,
    pub(super) query: String,
    replacement: String,
    match_case: bool,
    whole_word: bool,
    regular_expression: bool,
}

/// The matches of one search in one revision of the text.
#[derive(Clone, Debug, Default)]
struct Found {
    key: Option<(u64, String, FindOptions, Option<Range<usize>>)>,
    /// Each match as a byte range of the text and as a character range.
    bytes: Vec<Range<usize>>,
    chars: Vec<Range<usize>>,
    /// Each matched line once, as its line and the column of its first
    /// match, for the scroll bar's marks.
    places: Vec<(usize, usize)>,
    invalid: bool,
}

impl FindBar {
    /// What a session keeps of the bar.
    pub(super) fn view(&self) -> FindView {
        FindView {
            replacing: self.replacing,
            query: self.query.clone(),
            replacement: self.replacement.clone(),
            match_case: self.match_case,
            whole_word: self.whole_word,
            regular_expression: self.regular_expression,
        }
    }

    /// Put the search back as a session kept it, the bar closed. Its replace
    /// row comes back only over text that can be edited.
    pub(super) fn restore(&mut self, view: FindView, editable: bool) {
        *self = Self {
            replacing: view.replacing && editable,
            query: view.query,
            replacement: view.replacement,
            match_case: view.match_case,
            whole_word: view.whole_word,
            regular_expression: view.regular_expression,
            ..Self::default()
        };
    }

    /// Find in all files, when it was pressed since the owner last asked.
    pub(super) fn take_files_request(&mut self) -> Option<FindInFiles> {
        self.files_request.take()
    }

    fn options(&self) -> FindOptions {
        FindOptions {
            match_case: self.match_case,
            whole_word: self.whole_word,
            regular_expression: self.regular_expression,
            ..FindOptions::default()
        }
    }

    /// Whether there is a search to step through, with the bar open or
    /// closed.
    pub(super) fn has_search(&self) -> bool {
        !self.query.is_empty()
    }

    /// The matches, as character ranges in text order.
    pub(super) fn matches(&self) -> &[Range<usize>] {
        if self.open { &self.found.chars } else { &[] }
    }

    /// Find the matches again when the text, the search or an option has
    /// changed since they were found.
    fn refresh(&mut self, model: &TextDocumentModel) {
        let options = self.options();
        if let Some(scope) = self.scope.as_mut() {
            scope.follow(model);
        }
        let scope = self.scope.as_ref().map(|scope| scope.range.clone());
        if self
            .found
            .key
            .as_ref()
            .is_some_and(|(revision, query, found_with, found_in)| {
                *revision == model.revision()
                    && *query == self.query
                    && *found_with == options
                    && *found_in == scope
            })
        {
            return;
        }
        self.found = Found {
            key: Some((model.revision(), self.query.clone(), options, scope.clone())),
            ..Found::default()
        };
        if self.query.is_empty() {
            return;
        }
        let text = model.rope().to_string();
        let matches = match find_all_in_source_bounded(&text, &self.query, options, usize::MAX) {
            Ok(found) => found,
            Err(FindError::InvalidRegularExpression(_)) => {
                self.found.invalid = true;
                return;
            }
            Err(_) => return,
        };
        let (mut byte, mut char) = (0, 0);
        for found in matches.matches() {
            let bytes = found.byte_range();
            if bytes.start < byte {
                continue;
            }
            char += text[byte..bytes.start].chars().count();
            let start = char;
            char += text[bytes.clone()].chars().count();
            byte = bytes.end;
            if scope
                .as_ref()
                .is_some_and(|scope| start < scope.start || char > scope.end)
            {
                continue;
            }
            let place = model.line_column_for_char(start);
            if self.found.places.last().map(|(line, _)| *line) != Some(place.0) {
                self.found.places.push(place);
            }
            self.found.bytes.push(bytes);
            self.found.chars.push(start..char);
        }
    }

    /// The group the replacement names that the expression does not have.
    fn missing_group(&mut self) -> Option<&str> {
        let options = self.options();
        if !self.group.as_ref().is_some_and(|(query, with, by, _)| {
            *query == self.query && *with == options && *by == self.replacement
        }) {
            let missing = match replacement_refusal(&self.query, &self.replacement, options) {
                Some(FindError::NoSuchGroup(group)) => Some(group),
                _ => None,
            };
            self.group = Some((
                self.query.clone(),
                options,
                self.replacement.clone(),
                missing,
            ));
        }
        self.group.as_ref()?.3.as_deref()
    }

    /// The match the primary selection is, if it is one.
    fn selected(&self, model: &TextDocumentModel) -> Option<usize> {
        let selected = model.selections().last()?.range();
        self.found
            .chars
            .binary_search_by(|found| (found.start, found.end).cmp(&(selected.start, selected.end)))
            .ok()
    }
}

fn open_request_id(editor_id: Id) -> Id {
    editor_id.with("find-bar-open")
}

fn step_request_id(editor_id: Id) -> Id {
    editor_id.with("find-bar-step")
}

/// Close the find bar, and with it the lines the search was kept to.
pub(super) fn close(session: &mut VirtualEditorSession) {
    session.find.open = false;
    session.find.scope = None;
}

/// Open the find bar of the editor `editor_id` the next time it draws, with
/// its replace row when `replace`.
pub fn queue_open(context: &egui::Context, editor_id: Id, replace: bool) {
    context.data_mut(|data| data.insert_temp(open_request_id(editor_id), replace));
    context.request_repaint();
}

/// Take an open the editor was asked for: the bar opens with the keyboard in
/// its search, which a selection within one line becomes.
pub(super) fn take_open_request(
    context: &egui::Context,
    editor_id: Id,
    session: &mut VirtualEditorSession,
    editable: bool,
) {
    let Some(replace) =
        context.data_mut(|data| data.remove_temp::<bool>(open_request_id(editor_id)))
    else {
        return;
    };
    let bar = &mut session.find;
    bar.open = true;
    bar.replacing = replace && editable;
    bar.focus_query = true;
    if let Some(selected) = selected_search(&session.model) {
        bar.query = selected;
    }
}

/// The search a selection within one line makes.
fn selected_search(model: &TextDocumentModel) -> Option<String> {
    let selected = model.selected_text(*model.selections().last()?);
    (!selected.is_empty()
        && !selected.contains(['\n', '\r'])
        && selected.chars().count() <= SEEDED_QUERY_LIMIT)
        .then_some(selected)
}

/// Go to the next match in the editor `editor_id`, or to the one before it,
/// the next time it draws.
pub fn queue_step(context: &egui::Context, editor_id: Id, forward: bool) {
    context.data_mut(|data| data.insert_temp(step_request_id(editor_id), forward));
    context.request_repaint();
}

/// Take a step the editor was asked for: whether it goes forward.
pub(super) fn take_step_request(context: &egui::Context, editor_id: Id) -> Option<bool> {
    context.data_mut(|data| data.remove_temp::<bool>(step_request_id(editor_id)))
}

/// Select the next match of the last search, or the one before it, with the
/// bar open or closed. Before any search the selected text is searched for,
/// and with none selected the bar opens for one; it opens too to say that
/// nothing matches. Says whether the selection moved to a match.
pub(super) fn step(session: &mut VirtualEditorSession, forward: bool) -> bool {
    let bar = &mut session.find;
    if bar.query.is_empty() {
        let Some(selected) = selected_search(&session.model) else {
            bar.open = true;
            bar.focus_query = true;
            return false;
        };
        bar.query = selected;
    }
    bar.replaced = None;
    bar.refresh(&session.model);
    let moved = step_to_match(bar, &mut session.model, forward);
    bar.open |= !moved;
    moved
}

/// What a press in the bar asks of the text.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Step {
    /// The search or one of its options changed.
    Typed,
    Next,
    Previous,
    Replace,
    ReplaceAll,
    Close,
}

/// Draw the bar at the top of `ui` and carry out what was pressed in it.
/// Says whether the selection moved to a match, so the editor brings it
/// into view.
pub(super) fn show(
    ui: &mut Ui,
    editor_id: Id,
    session: &mut VirtualEditorSession,
    editable: bool,
    style: &VirtualEditorStyle<'_>,
) -> bool {
    let tokens = Tokens::get(ui.ctx());
    let control = compact_height(&tokens.metrics);
    let row = control + 2.0 * BAR_PADDING;
    let replacing = session.find.replacing && editable;
    let height = if replacing { 2.0 * row } else { row };
    let (rect, _) = ui.allocate_exact_size(Vec2::new(ui.available_width(), height), Sense::hover());
    ui.painter().rect_filled(rect, 0.0, tokens.color.bg_panel);
    ui.painter().hline(
        rect.x_range(),
        rect.bottom() - 0.5,
        Stroke::new(1.0, style.border),
    );
    let mut bar_ui = ui.new_child(
        UiBuilder::new()
            .max_rect(rect.shrink2(Vec2::new(BAR_PADDING * 2.0, BAR_PADDING)))
            .layout(Layout::top_down(Align::Min)),
    );
    bar_ui.spacing_mut().item_spacing = Vec2::new(BAR_GAP, 2.0 * BAR_PADDING);
    bar_ui.spacing_mut().interact_size.y = control;
    let step = bar_rows(
        &mut bar_ui,
        editor_id,
        &mut session.find,
        &session.model,
        editable,
        style,
        control,
    );
    if step.is_some() {
        session.find.replaced = None;
    }
    let moved = match step {
        Some(Step::Close) => {
            close(session);
            ui.memory_mut(|memory| memory.request_focus(editor_id));
            false
        }
        Some(Step::Typed) => {
            // The count beside the search says which match this is.
            ui.ctx().request_repaint();
            show_first_match(&mut session.find, &mut session.model)
        }
        Some(Step::Next) => step_to_match(&session.find, &mut session.model, true),
        Some(Step::Previous) => step_to_match(&session.find, &mut session.model, false),
        Some(Step::Replace) if editable => replace_selected(&mut session.find, &mut session.model),
        Some(Step::ReplaceAll) if editable => {
            let count = replace_all(&mut session.find, &mut session.model);
            session.find.replaced = Some((session.model.revision(), count));
            false
        }
        _ => false,
    };
    // The button pressed has nothing left to do, and a button that does
    // nothing holds no keyboard.
    if step == Some(Step::ReplaceAll)
        || step == Some(Step::Replace) && session.find.found.chars.is_empty()
    {
        ui.memory_mut(|memory| memory.request_focus(replacement_field_id(editor_id)));
    }
    moved
}

/// Whether Escape was pressed on `control` of the bar, which closes the bar
/// wherever in it the keyboard is.
fn left_by_escape(ui: &Ui, control: &egui::Response) -> bool {
    report_escape_owner(control);
    control.lost_focus() && ui.input(|input| input.key_pressed(Key::Escape))
}

/// Whether `button` of the bar was pressed; Escape on it asks to close the
/// bar.
fn pressed(ui: &Ui, button: &egui::Response, step: &mut Option<Step>) -> bool {
    if left_by_escape(ui, button) {
        *step = Some(Step::Close);
    }
    button.clicked()
}

/// The bar's rows; what was pressed.
fn bar_rows(
    ui: &mut Ui,
    editor_id: Id,
    bar: &mut FindBar,
    model: &TextDocumentModel,
    editable: bool,
    style: &VirtualEditorStyle<'_>,
    control: f32,
) -> Option<Step> {
    let messages = style.messages;
    let square = Vec2::splat(control);
    let mut step = None;
    let field_width = FIELD_WIDTH.min((ui.available_width() * 0.45).max(120.0));
    ui.horizontal(|ui| {
        if editable {
            let (icon, label) = if bar.replacing {
                (WorkbenchIcon::ChevronDown, MessageId::EditorFindHideReplace)
            } else {
                (
                    WorkbenchIcon::ChevronRight,
                    MessageId::EditorFindShowReplace,
                )
            };
            let label = messages.text(label);
            let button = icon_button(ui, icon, &label, false, square).on_hover_text(&label);
            if pressed(ui, &button, &mut step) {
                bar.replacing = !bar.replacing;
            }
        }
        let query_id = super::find_field_id(editor_id);
        let hint = messages.text(MessageId::EditorFindField);
        let field = compact_field(
            ui,
            egui::TextEdit::singleline(&mut bar.query)
                .id(query_id)
                .hint_text(hint.as_str())
                .font(style.font.clone())
                .margin(egui::Margin::symmetric(6, 2)),
            Vec2::new(field_width, control),
        );
        if bar.focus_query {
            bar.focus_query = false;
            field.request_focus();
            select_all(ui.ctx(), query_id, &bar.query);
        }
        if field.changed() {
            step = Some(Step::Typed);
        }
        if left_by_escape(ui, &field) {
            step = Some(Step::Close);
        } else if field.lost_focus() {
            // Shift as the Enter press carried it, whatever the frame's
            // modifiers say.
            let enter = ui.input(|input| {
                input.events.iter().find_map(|event| match event {
                    egui::Event::Key {
                        key: Key::Enter,
                        pressed: true,
                        modifiers,
                        ..
                    } => Some(modifiers.shift),
                    _ => None,
                })
            });
            if let Some(shift) = enter {
                step = Some(if shift { Step::Previous } else { Step::Next });
                field.request_focus();
            }
        }
        // The replacement comes after the search, before either row's
        // buttons, for the Tab key as for the eye.
        if bar.replacing && editable {
            let below = egui::Rect::from_min_size(
                field.rect.left_top() + Vec2::new(0.0, control + 2.0 * BAR_PADDING),
                Vec2::new(field_width, control),
            );
            let mut row = ui.new_child(UiBuilder::new().max_rect(below));
            step = replacement_field(&mut row, editor_id, bar, style, below.size()).or(step);
        }
        for (on, icon, label) in [
            (
                &mut bar.match_case,
                WorkbenchIcon::MatchCase,
                MessageId::EditorFindMatchCase,
            ),
            (
                &mut bar.whole_word,
                WorkbenchIcon::WholeWord,
                MessageId::EditorFindWholeWord,
            ),
            (
                &mut bar.regular_expression,
                WorkbenchIcon::RegularExpression,
                MessageId::EditorFindRegularExpression,
            ),
        ] {
            let label = messages.text(label);
            let button = icon_button(ui, icon, &label, *on, square).on_hover_text(&label);
            if pressed(ui, &button, &mut step) {
                *on = !*on;
                step = Some(Step::Typed);
            }
        }
        let label = messages.text(MessageId::EditorFindInSelection);
        let button = icon_button(
            ui,
            WorkbenchIcon::FindInSelection,
            &label,
            bar.scope.is_some(),
            square,
        )
        .on_hover_text(&label);
        if pressed(ui, &button, &mut step) {
            bar.scope = match bar.scope {
                Some(_) => None,
                None => Some(Scope::of_selection(model)),
            };
        }
        // The search as edited this frame, so what the bar says and what a
        // step acts on are its matches.
        bar.refresh(model);
        let selected = bar.selected(model);
        let count = bar.found.chars.len();
        let (summary, color) = if bar.found.invalid {
            (
                messages.text(MessageId::EditorFindInvalidExpression),
                style.error,
            )
        } else if bar.query.is_empty() {
            (String::new(), style.text_dim)
        } else if let Some((_, count)) = bar
            .replaced
            .filter(|(revision, _)| *revision == model.revision())
        {
            let count = count.to_string();
            (
                messages.format(MessageId::EditorFindReplaced, &[("count", count.as_str())]),
                style.text_dim,
            )
        } else if let Some(index) = selected {
            let current = (index + 1).to_string();
            let total = count.to_string();
            (
                messages.format(
                    MessageId::EditorFindPosition,
                    &[("current", current.as_str()), ("count", total.as_str())],
                ),
                style.text_dim,
            )
        } else {
            let total = count.to_string();
            (
                match count {
                    0 => messages.text(MessageId::EditorFindNoMatches),
                    1 => messages.text(MessageId::EditorFindOneMatch),
                    _ => {
                        messages.format(MessageId::EditorFindMatches, &[("count", total.as_str())])
                    }
                },
                if count == 0 {
                    style.warning
                } else {
                    style.text_dim
                },
            )
        };
        ui.add(egui::Label::new(egui::RichText::new(summary).color(color)).selectable(false));
        ui.add_enabled_ui(count > 0, |ui| {
            for (icon, label, goes) in [
                (
                    WorkbenchIcon::ChevronUp,
                    MessageId::EditorFindPrevious,
                    Step::Previous,
                ),
                (
                    WorkbenchIcon::ChevronDown,
                    MessageId::EditorFindNext,
                    Step::Next,
                ),
            ] {
                let label = messages.text(label);
                let button = icon_button(ui, icon, &label, false, square).on_hover_text(&label);
                if pressed(ui, &button, &mut step) {
                    step = Some(goes);
                }
            }
        });
        if style.find_in_files {
            let label = messages.text(MessageId::EditorFindInAllFiles);
            let button = Button::new(&label)
                .compact()
                .enabled(!bar.query.is_empty() && !bar.found.invalid)
                .show(ui);
            if pressed(ui, &button, &mut step) {
                bar.files_request = Some(FindInFiles {
                    query: bar.query.clone(),
                    options: bar.options(),
                });
            }
        }
        ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
            let label = messages.text(MessageId::EditorFindClose);
            let button =
                icon_button(ui, WorkbenchIcon::Close, &label, false, square).on_hover_text(&label);
            if pressed(ui, &button, &mut step) {
                step = Some(Step::Close);
            }
        });
    });
    if bar.replacing && editable {
        ui.horizontal(|ui| {
            // Past the replacement field, which the row above has drawn.
            ui.add_space(control + BAR_GAP + field_width + BAR_GAP);
            let missing = bar.missing_group().map(|group| {
                messages.format(MessageId::EditorFindNoSuchGroup, &[("group", group)])
            });
            let any = !bar.found.chars.is_empty() && missing.is_none();
            for (label, asks) in [
                (MessageId::EditorFindReplace, Step::Replace),
                (MessageId::EditorFindReplaceAll, Step::ReplaceAll),
            ] {
                let button = Button::new(&messages.text(label))
                    .compact()
                    .enabled(any)
                    .show(ui);
                if pressed(ui, &button, &mut step) {
                    step = Some(asks);
                }
            }
            if let Some(missing) = missing {
                let missing = egui::RichText::new(missing).color(style.error);
                ui.add(egui::Label::new(missing).selectable(false).truncate());
            }
        });
    }
    step
}

/// The replacement's field, at the top of `ui`; what was asked for in it.
fn replacement_field(
    ui: &mut Ui,
    editor_id: Id,
    bar: &mut FindBar,
    style: &VirtualEditorStyle<'_>,
    size: Vec2,
) -> Option<Step> {
    let hint = style.messages.text(MessageId::EditorFindReplaceField);
    let field = compact_field(
        ui,
        egui::TextEdit::singleline(&mut bar.replacement)
            .id(replacement_field_id(editor_id))
            .hint_text(hint.as_str())
            .font(style.font.clone())
            .margin(egui::Margin::symmetric(6, 2)),
        size,
    );
    if left_by_escape(ui, &field) {
        return Some(Step::Close);
    }
    if field.lost_focus() && ui.input(|input| input.key_pressed(Key::Enter)) {
        field.request_focus();
        return Some(Step::Replace);
    }
    None
}

/// A field of the bar, `size` big: as tall as the bar's other controls
/// rather than a form's, so the replace row fits under the search.
fn compact_field(ui: &mut Ui, edit: egui::TextEdit<'_>, size: Vec2) -> egui::Response {
    ui.add_sized(size, edit.vertical_align(Align::Center))
}

/// Select the whole of the search field's text, so typing replaces it.
fn select_all(context: &egui::Context, field_id: Id, text: &str) {
    let mut state = egui::text_edit::TextEditState::load(context, field_id).unwrap_or_default();
    state
        .cursor
        .set_char_range(Some(egui::text::CCursorRange::two(
            egui::text::CCursor::new(0),
            egui::text::CCursor::new(text.chars().count()),
        )));
    state.store(context, field_id);
}

/// Select the next match after the selection, or the one before it,
/// wrapping at either end of the text. Says whether one was selected.
fn step_to_match(bar: &FindBar, model: &mut TextDocumentModel, forward: bool) -> bool {
    let matches = &bar.found.chars;
    if matches.is_empty() {
        return false;
    }
    let Some(selected) = model.selections().last().map(|selection| selection.range()) else {
        return false;
    };
    let index = if forward {
        let mut next = matches.partition_point(|found| found.start < selected.end);
        // An expression that matches nothing at the caret is there already.
        if matches.get(next) == Some(&selected) {
            next += 1;
        }
        if next == matches.len() { 0 } else { next }
    } else {
        matches
            .partition_point(|found| found.start < selected.start)
            .checked_sub(1)
            .unwrap_or(matches.len() - 1)
    };
    select_match(model, matches[index].clone());
    true
}

/// Select the first match at or after where the typing began, or the text's
/// first when none is left there; with no match the caret goes back to where
/// it began. Says the selection moved.
fn show_first_match(bar: &mut FindBar, model: &mut TextDocumentModel) -> bool {
    let Some(selected) = model.selections().last().map(|selection| selection.range()) else {
        return false;
    };
    let from = match &bar.typed {
        Some(typed) if typed.shown == selected && typed.revision == model.revision() => typed.from,
        _ => selected.start,
    };
    let matches = &bar.found.chars;
    let shown = matches
        .get(matches.partition_point(|found| found.start < from))
        .or_else(|| matches.first())
        .cloned()
        .unwrap_or(from..from);
    select_match(model, shown.clone());
    bar.typed = Some(Typed {
        from,
        shown,
        revision: model.revision(),
    });
    true
}

fn select_match(model: &mut TextDocumentModel, found: Range<usize>) {
    let line = model.line_column_for_char(found.start).0;
    model.unfold_at_line(line);
    model.set_selections(vec![TextSelection {
        anchor: found.start,
        cursor: found.end,
    }]);
}

/// Replace the selected match and select the next; with no match selected,
/// select the next. Says whether the selection moved to a match.
fn replace_selected(bar: &mut FindBar, model: &mut TextDocumentModel) -> bool {
    let Some(index) = bar.selected(model) else {
        return step_to_match(bar, model, true);
    };
    let Some(replacement) = replacements(bar, model, &[bar.found.bytes[index].clone()])
        .and_then(|mut replaced| replaced.pop())
    else {
        return false;
    };
    if !model.replace_at_selections(&[replacement]) {
        return false;
    }
    bar.refresh(model);
    step_to_match(bar, model, true);
    true
}

/// Replace every match as one step of the history, the caret left after
/// the first replacement; how many were replaced.
fn replace_all(bar: &mut FindBar, model: &mut TextDocumentModel) -> usize {
    let Some(replaced) = replacements(bar, model, &bar.found.bytes) else {
        return 0;
    };
    if replaced.len() != bar.found.chars.len() {
        return 0;
    }
    model.set_selections(
        bar.found
            .chars
            .iter()
            .map(|found| TextSelection {
                anchor: found.start,
                cursor: found.end,
            })
            .collect(),
    );
    let done = model.replace_at_selections(&replaced);
    if done && let Some(first) = model.selections().first().copied() {
        model.set_selections(vec![TextSelection::caret(first.cursor)]);
    }
    bar.refresh(model);
    if done { replaced.len() } else { 0 }
}

/// What each of the matches at `bytes` becomes, a regular expression's
/// groups filled in.
fn replacements(
    bar: &FindBar,
    model: &TextDocumentModel,
    bytes: &[Range<usize>],
) -> Option<Vec<String>> {
    let text = model.rope().to_string();
    let outcome = replace_source_ranges(
        &text,
        &bar.query,
        &bar.replacement,
        bar.options(),
        bytes,
        false,
    )
    .ok()?;
    Some(
        outcome
            .replaced_ranges()
            .iter()
            .map(|range| outcome.source()[range.clone()].to_owned())
            .collect(),
    )
}

/// Mark the matches on `line`: each one a wash of the accent, the selected
/// one the accent itself. What comes back is the ink each one's text reads
/// in on that ground, by its columns in the line: the colours code is written
/// in are made for the page's own ground.
#[allow(clippy::too_many_arguments)]
pub(super) fn paint_matches(
    painter: &egui::Painter,
    model: &TextDocumentModel,
    bar: &FindBar,
    line: usize,
    row_rect: egui::Rect,
    code_origin_x: f32,
    char_width: f32,
    style: &VirtualEditorStyle<'_>,
) -> Vec<(Range<usize>, Color32)> {
    let mut inks = Vec::new();
    let Some(span) = model.line_content_char_range(line) else {
        return inks;
    };
    if let Some(scope) = bar.scope.as_ref().filter(|_| bar.open) {
        let range = &scope.range;
        let (start, end) = (range.start.max(span.start), range.end.min(span.end));
        // A line break inside the stretch is shaded half a cell wide, so a
        // blank line in it reads as searched.
        let past_end = range.end > span.end && range.start <= span.end;
        if start < end || (past_end && start <= end) {
            let x0 = code_origin_x + model.cell_at(line, start - span.start) as f32 * char_width;
            let x1 = code_origin_x
                + model.cell_at(line, end.max(start) - span.start) as f32 * char_width
                + if past_end { char_width * 0.5 } else { 0.0 };
            painter.rect_filled(
                egui::Rect::from_min_max(
                    egui::pos2(x0, row_rect.top()),
                    egui::pos2(x1, row_rect.bottom()),
                ),
                0.0,
                style.selection_background.gamma_multiply(SCOPE_FILL),
            );
        }
    }
    let matches = bar.matches();
    if matches.is_empty() {
        return inks;
    }
    let selected = model.selections().last().map(|selection| selection.range());
    let first = matches.partition_point(|found| found.end <= span.start);
    for found in matches[first..]
        .iter()
        .take_while(|found| found.start < span.end.max(span.start + 1))
    {
        let start = found.start.max(span.start) - span.start;
        let end = found.end.min(span.end).max(found.start.max(span.start)) - span.start;
        let x0 = code_origin_x + model.cell_at(line, start) as f32 * char_width;
        let x1 = code_origin_x + model.cell_at(line, end) as f32 * char_width;
        let rect = egui::Rect::from_min_max(
            egui::pos2(x0, row_rect.top() + 1.0),
            egui::pos2(x1.max(x0 + 2.0), row_rect.bottom() - 1.0),
        );
        if selected.as_ref() == Some(found) {
            painter.rect_filled(rect, 2.0, style.accent);
            let on_accent = Tokens::get(painter.ctx()).color.accent_ink;
            inks.push((start..end, on_accent));
        } else {
            painter.rect_filled(rect, 2.0, style.accent.gamma_multiply(MATCH_FILL));
            inks.push((start..end, style.text));
        }
    }
    inks
}

/// Mark on the scroll bar, along `track`'s right edge, the rows the
/// matches are on: where they stand in the view while the whole text fits
/// it, and in proportion down the scroll bar once it does not. A match
/// inside a fold marks the fold's row.
pub(super) fn paint_ticks(
    painter: &egui::Painter,
    session: &VirtualEditorSession,
    track: egui::Rect,
    style: &VirtualEditorStyle<'_>,
) {
    let bar = &session.find;
    if !bar.open || bar.found.places.is_empty() {
        return;
    }
    let content_height = super::content_size(session, style, 0.0).y;
    let scale = track.height() / content_height.max(track.height());
    let x = (track.right() - TICK_WIDTH - 1.0)..=(track.right() - 1.0);
    let mut last_top = f32::NEG_INFINITY;
    for &(line, column) in &bar.found.places {
        let row = session
            .rows
            .row_of(&session.model, line, column)
            .map(|(row, _)| row)
            .or_else(|| {
                session
                    .model
                    .projected_visible_row_for_logical_line(line)
                    .map(|visible_row| session.rows.first_row_of(visible_row))
            });
        let Some(row) = row else {
            continue;
        };
        let centre = track.top() + (row as f32 + 0.5) * style.line_height * scale;
        let top = (centre - TICK_HEIGHT * 0.5)
            .clamp(track.top(), (track.bottom() - TICK_HEIGHT).max(track.top()));
        if top - last_top < TICK_SPACING {
            continue;
        }
        last_top = top;
        painter.rect_filled(
            egui::Rect::from_x_y_ranges(x.clone(), top..=(top + TICK_HEIGHT)),
            0.0,
            style.accent,
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Find in selection keeps the matches to the selection it was turned
    /// on with, and that stretch follows the edits made before and in it.
    #[test]
    fn find_in_selection_keeps_to_its_stretch_through_edits() {
        let source = "v1 = V(a);\nv2 = V(b);\nv3 = V(c);\n";
        let mut model = TextDocumentModel::from_source(source);
        let second = source.find("v2").expect("the second line");
        let third = source.find("v3").expect("the third line");
        model.set_selections(vec![TextSelection {
            anchor: second,
            cursor: third,
        }]);
        let mut bar = FindBar {
            open: true,
            query: "V(".to_owned(),
            ..FindBar::default()
        };
        bar.refresh(&model);
        assert_eq!(bar.matches().len(), 3, "the whole text, before the scope");
        bar.scope = Some(Scope::of_selection(&model));
        bar.refresh(&model);
        assert_eq!(bar.matches().len(), 1);
        assert_eq!(bar.matches()[0], second + 5..second + 7);

        // Text put in before the stretch moves it, and a match there stays
        // outside it.
        model.replace_range_transaction(0..0, "// V(\n", vec![TextSelection::caret(0)]);
        bar.refresh(&model);
        let moved = second + 6;
        assert_eq!(bar.matches().len(), 1);
        assert_eq!(bar.matches()[0], moved + 5..moved + 7);

        // Text put in at its start is in it.
        model.replace_range_transaction(moved..moved, "V(x) ", vec![TextSelection::caret(0)]);
        bar.refresh(&model);
        assert_eq!(bar.matches(), &[moved..moved + 2, moved + 10..moved + 12]);
    }
}
