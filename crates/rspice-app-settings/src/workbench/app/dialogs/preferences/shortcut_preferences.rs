//! Mockup-defined shortcut Preferences page and transactional binding editor.

pub mod capture;

use capture::*;

use std::time::Duration;

use egui::{Context, Key, Modifiers, Ui};

use crate::state::command_catalog::{CommandCatalog, CommandKey, CommandPlatform, ShortcutContext};
use crate::state::shortcuts::{
    ChordTimeoutPolicy, CollidingKey, MAX_SHORTCUT_SEQUENCE_STROKES, ProtectedShortcutPolicy,
    ShortcutBindingSlot, ShortcutPreferences, ShortcutProfileAudit, ShortcutProfileIssue,
    ShortcutProfileIssueCode, ShortcutProfileIssueSeverity, ShortcutSequence, ShortcutStroke,
    SingleKeyCanvasPolicy,
};
use crate::ui::icons::Icon;
use crate::ui::theme::{self, FontWeight};
use crate::ui::tokens::{self, Tokens};
use crate::ui::widgets::table::{
    CELL_PAD, Cell, Column, DataTable, RowKey, TableState, fitted_standard_width,
};
use crate::ui::widgets::{
    Button, DIALOG_BODY_INSET, DIALOG_SEARCH_WIDTH, Dialog, DialogChoice, DialogHintTone,
    DialogSize, DialogTransactionTone, Problem, dialog_band, search_field, select,
};
use crate::workbench::framework::command_registry::Registry;
use rspice_app_workbench::workbench::app_state::session::shortcuts::runtime_command_platform;

use super::preferences_shell::{
    control_width, preference_row, searchable_row, section_heading, value_column,
};
use super::{PreferencePageActions, PreferencesDialogs};

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum ShortcutEditorContext {
    #[default]
    All,
    Global,
    Schematic,
    Simulation,
    Results,
    Verification,
    Models,
    SourceEditor,
    /// The commands, of any context, whose keys keep the profile from being
    /// saved.
    Problems,
}

impl ShortcutEditorContext {
    pub const ALL: [Self; 9] = [
        Self::All,
        Self::Global,
        Self::Schematic,
        Self::Simulation,
        Self::Results,
        Self::Verification,
        Self::Models,
        Self::SourceEditor,
        Self::Problems,
    ];

    pub(crate) const fn label(self) -> &'static str {
        match self {
            Self::All => "All contexts",
            Self::Global => "Global",
            Self::Schematic => "Schematic",
            Self::Simulation => "Simulation",
            Self::Results => "Results",
            Self::Verification => "Verification",
            Self::Models => "Models",
            Self::SourceEditor => "Source editor",
            Self::Problems => "Commands with a problem",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ShortcutCaptureTarget {
    pub command: CommandKey,
    pub slot: crate::state::shortcuts::ShortcutBindingSlot,
}

/// Retained transaction state for the command-binding editor. Visible
/// controls mutate `draft`; the live profile is replaced only by validated
/// Save.
#[derive(Debug, Clone, Default)]
pub struct ShortcutEditorState {
    pub open: bool,
    pub original: Option<crate::state::shortcuts::ShortcutPreferences>,
    pub draft: Option<crate::state::shortcuts::ShortcutPreferences>,
    pub query: String,
    pub context: ShortcutEditorContext,
    pub selected_command: Option<CommandKey>,
    pub recording: Option<ShortcutCaptureTarget>,
    pub capture_strokes: Vec<crate::state::shortcuts::ShortcutStroke>,
    pub capture_last_input_at: Option<f64>,
    pub dirty: bool,
    /// A browser CAS is in flight. The draft remains isolated and the editor
    /// cannot close or launch a second publication until completion.
    pub persistence_pending: bool,
    pub discard_confirmation: bool,
    /// Why the last key was not taken or the last save not made, until the
    /// next edit.
    pub error_summary: Option<String>,
    pub repair_receipt: Option<String>,
    /// The key to bring into view and give the keyboard in the next frame.
    pub focus_error: Option<ShortcutCaptureTarget>,
    /// The table's own memory: its selection, sort and column widths.
    pub table: TableState,
}

impl ShortcutEditorState {
    pub fn open(&mut self, profile: &crate::state::shortcuts::ShortcutPreferences) {
        *self = Self {
            open: true,
            original: Some(profile.clone()),
            draft: Some(profile.clone()),
            ..Self::default()
        };
    }

    pub fn close_and_discard(&mut self) {
        *self = Self::default();
    }

    /// Put `newer`, the profile now in use, under what was changed in the
    /// draft. `false` when it is the one the draft was begun from.
    pub(super) fn take_up_newer(
        &mut self,
        newer: &crate::state::shortcuts::ShortcutPreferences,
    ) -> bool {
        let (Some(original), Some(draft)) = (&self.original, &self.draft) else {
            return false;
        };
        if original == newer {
            return false;
        }
        let Some(both) =
            crate::workbench::shortcuts::library_persistence::rebased(draft, original, newer)
        else {
            return false;
        };
        self.draft = Some(both);
        self.original = Some(newer.clone());
        true
    }
}

/// The room of Ctrl+Shift+Backspace, the longest key a command comes with, and
/// of the button that clears it.
const KEY_COLUMN_WIDTH: f32 = 186.0;
const CONTEXT_SELECT_WIDTH: f32 = 190.0;

pub fn render_page(
    ui: &mut Ui,
    state: &mut PreferencesDialogs<'_>,
    actions: &mut PreferencePageActions,
) {
    // A read-only five-column table of eleven hand-picked commands used to
    // open this page. The editor below it is the searchable list of every
    // command in the registry, so the table was a sample of the real thing
    // presented as the thing itself, and nothing on it could be changed.
    searchable_row(
        ui,
        "Key bindings",
        "Record keys, resolve conflicts, set alternates and reset individual commands.",
        &["keyboard", "shortcuts", "hotkeys", "keymap"],
        |ui| {
            value_column(ui, |ui| {
                if Button::new("Edit shortcuts\u{2026}")
                    .accent()
                    .show(ui)
                    .clicked()
                {
                    actions.open_shortcut_editor = true;
                }
            });
        },
    );

    section_heading(ui, "Key handling");
    // A browser commit is asynchronous. Keep showing the candidate selected
    // by the user while the persist-before-live owner has the controls locked.
    let policy_pending = state.shortcut_policy_candidate.is_some();
    let mut policy_draft = state
        .shortcut_policy_candidate
        .as_ref()
        .unwrap_or_else(|| state.model.preferences.shortcuts())
        .clone();
    ui.add_enabled_ui(!policy_pending, |ui| {
        render_policy_rows(ui, &mut policy_draft);
    });
    queue_policy_candidate(
        actions,
        state.model.preferences.shortcuts(),
        policy_draft,
        policy_pending,
    );
}

pub fn queue_policy_candidate(
    actions: &mut PreferencePageActions,
    live: &ShortcutPreferences,
    candidate: ShortcutPreferences,
    pending: bool,
) {
    if !pending && candidate != *live {
        actions.shortcut_policy_candidate = Some(candidate);
    }
}

fn render_policy_rows(ui: &mut Ui, profile: &mut ShortcutPreferences) {
    let current = profile.policies().single_key_canvas();
    if let Some(index) = policy_select(
        ui,
        "Single-key canvas commands",
        "Disable unmodified placement keys for voice input or assistive typing workflows.",
        "preferences.shortcuts.single-key-canvas",
        current.label(),
        SingleKeyCanvasPolicy::ALL
            .iter()
            .map(|value| value.label().to_owned())
            .collect(),
    ) {
        profile
            .policies_mut()
            .set_single_key_canvas(SingleKeyCanvasPolicy::ALL[index]);
    }

    let current = profile.policies().chord_timeout();
    if let Some(index) = policy_select(
        ui,
        "Chord timeout",
        "How long RSpice waits for the next key of a multi-key shortcut.",
        "preferences.shortcuts.chord-timeout",
        current.label(),
        ChordTimeoutPolicy::ALL
            .iter()
            .map(|value| value.label().to_owned())
            .collect(),
    ) {
        profile
            .policies_mut()
            .set_chord_timeout(ChordTimeoutPolicy::ALL[index]);
    }

    // "Protected platform shortcuts" and "Context precedence" rows used to
    // follow. The first only changed how loudly the editor's audit reported
    // nine commands; the second reordered a resolver nobody needs to tune.
    // Both values stay in the shortcut file at what RSpice ships.
}

fn policy_select(
    ui: &mut Ui,
    title: &str,
    help: &str,
    id: &str,
    current: &str,
    options: Vec<String>,
) -> Option<usize> {
    let mut picked = None;
    preference_row(ui, title, help, |ui| {
        value_column(ui, |ui| {
            picked = select(ui, id, title, current, &options, control_width(ui));
        });
    });
    picked
}

/// The columns of the editor's table, in order.
const PRIMARY_COLUMN: usize = 2;
const ALTERNATE_COLUMN: usize = 3;
const TAKE_COLUMN: usize = 5;

pub fn render_editor(ctx: &Context, state: &mut PreferencesDialogs<'_>) {
    if !state.shortcut_editor.open {
        return;
    }

    if !state.shortcut_editor.persistence_pending {
        process_key_capture(ctx, state.shortcut_editor, state.commands);
    }

    let audit = shown_audit(ctx, state.shortcut_editor, state.commands);
    let errors = blocking_issue_count(&audit);
    let idle =
        state.shortcut_editor.recording.is_none() && !state.shortcut_editor.persistence_pending;
    let save_enabled = state.shortcut_editor.dirty && idle && errors == 0;
    let hidden = hidden_problem_rows(ctx, state.shortcut_editor, &audit, state.commands);
    let mut show_hidden = false;
    let mut remove_unreadable = false;

    let choice = {
        let editor = &mut state.shortcut_editor;
        let cancel_label = if editor.discard_confirmation {
            "Discard changes"
        } else {
            "Cancel"
        };
        let transaction_state = if editor.persistence_pending {
            Some((
                DialogTransactionTone::Progress,
                "Saving",
                "Controls unlock when the shortcuts are saved.".to_owned(),
            ))
        } else if editor.discard_confirmation {
            Some((
                DialogTransactionTone::Error,
                "Unsaved shortcut changes",
                "Discard changes closes this editor without applying the draft.".to_owned(),
            ))
        } else {
            editor.error_summary.as_deref().map(|summary| {
                (
                    DialogTransactionTone::Error,
                    "Shortcut profile requires attention",
                    summary.to_owned(),
                )
            })
        };
        let mut dialog = Dialog::new("Keyboard shortcut editor", "Save shortcut profile")
            .description("Change the keys for any command, resolve conflicts, and save.")
            .size(DialogSize::CapabilityReview)
            .fill_available_height()
            .primary_enabled(save_enabled)
            .primary_on_enter(false)
            .ghost(cancel_label)
            .modified(editor.dirty)
            .flush_body()
            .manual_body_scroll();
        if let Some((tone, title, detail)) = transaction_state.as_ref() {
            dialog = dialog.transaction_state(*tone, *title, detail.as_str());
        }
        if holds_unreadable_entries(&audit) {
            dialog = dialog
                .hint("Some entries of this profile are not commands or keys that RSpice can read. The profile can be saved once they are removed.")
                .hint_tone(DialogHintTone::Error)
                .leading_enabled(
                    "Remove unreadable entries",
                    !editor.persistence_pending,
                    &mut remove_unreadable,
                );
        } else if hidden > 0 {
            let words = if hidden == 1 {
                "This filter hides a command with a problem. Show it.".to_owned()
            } else {
                format!("This filter hides {hidden} commands with a problem. Show them.")
            };
            dialog = dialog
                .hint(words)
                .hint_tone(DialogHintTone::Error)
                .hint_link(&mut show_hidden);
        } else if let Some(removed) = editor.repair_receipt.as_deref() {
            // Which identifiers went is the only part of a repair the rows
            // cannot show, so it is the only part that is reported.
            dialog = dialog.hint(removed);
        }
        if errors > 0 {
            let things = if errors == 1 { "problem" } else { "problems" };
            dialog = dialog.footer_problem(format!("{errors} {things} to fix before saving"));
        }
        dialog.show(ctx, |ui| {
            ui.add_enabled_ui(!editor.persistence_pending, |ui| {
                render_editor_body(ui, editor, &audit, state.commands);
            });
        })
    };
    if remove_unreadable {
        repair_invalid_entries(state.shortcut_editor, state.commands);
    }
    if show_hidden {
        show_problems(ctx, state.shortcut_editor, state.commands);
    }

    match choice {
        DialogChoice::Primary => commit_editor(ctx, state),
        DialogChoice::Ghost | DialogChoice::Cancelled => {
            if state.shortcut_editor.persistence_pending {
                #[cfg(target_arch = "wasm32")]
                if state
                    .shortcut_library_parts()
                    .cancel_pending_shortcut_library_publication()
                {
                    *state.shortcut_library_publication_continuation = None;
                    state.shortcut_editor.close_and_discard();
                } else {
                    state.shortcut_editor.error_summary = Some(
                        "The shortcuts are already being saved. Keep this editor open until it finishes."
                            .to_owned(),
                    );
                }
            } else {
                request_editor_cancel(state);
            }
        }
        DialogChoice::None | DialogChoice::Secondary => {}
    }
}

/// What is wrong with the draft, of what a reader here is told.
fn shown_audit(
    ctx: &Context,
    editor: &ShortcutEditorState,
    registry: &Registry,
) -> ShortcutProfileAudit {
    let here = runtime_command_platform(ctx);
    let draft = editor.draft.as_ref().expect("open editor owns a draft");
    draft
        .audit(registry)
        .shown_on(|platform| is_shown(here, platform))
}

/// Whether the profile has entries no row of the table can put right.
fn holds_unreadable_entries(audit: &ShortcutProfileAudit) -> bool {
    audit.issues().iter().any(|issue| {
        issue.severity() == ShortcutProfileIssueSeverity::Error
            && (issue.command_id().is_none() || is_unreadable(issue.code()))
    })
}

const fn is_unreadable(code: ShortcutProfileIssueCode) -> bool {
    matches!(
        code,
        ShortcutProfileIssueCode::MalformedCommandId
            | ShortcutProfileIssueCode::MalformedOverride
            | ShortcutProfileIssueCode::MalformedKey
            | ShortcutProfileIssueCode::InvalidBinding
    )
}

/// How many commands have a problem that no row the filter leaves tells of.
/// A conflict is told by the row of either command.
fn hidden_problem_rows(
    ctx: &Context,
    editor: &ShortcutEditorState,
    audit: &ShortcutProfileAudit,
    registry: &Registry,
) -> usize {
    let errors = |issue: &&ShortcutProfileIssue| {
        issue.severity() == ShortcutProfileIssueSeverity::Error && issue.command_id().is_some()
    };
    if !audit.issues().iter().any(|issue| errors(&issue)) {
        return 0;
    }
    let here = runtime_command_platform(ctx);
    let listed = filtered_commands(editor, here, ctx.os(), registry);
    let untold = audit
        .issues()
        .iter()
        .filter(errors)
        .filter(|issue| !listed.iter().any(|command| issue.concerns(*command)))
        .collect::<Vec<_>>();
    let commands = registry.commands().iter();
    commands
        .filter(|command| untold.iter().any(|issue| issue.concerns(**command)))
        .count()
}

/// List the commands with a problem and stand on the first.
fn show_problems(ctx: &Context, editor: &mut ShortcutEditorState, registry: &Registry) {
    cancel_capture(editor);
    editor.query.clear();
    editor.context = ShortcutEditorContext::Problems;
    show_first_error(ctx, editor, registry);
}

fn render_editor_body(
    ui: &mut Ui,
    editor: &mut ShortcutEditorState,
    audit: &ShortcutProfileAudit,
    registry: &Registry,
) {
    editor_toolbar(ui, editor);

    let here = runtime_command_platform(ui.ctx());
    let commands = filtered_commands(editor, here, ui.ctx().os(), registry);
    if ui.is_enabled()
        && editor
            .selected_command
            .is_some_and(|selected| !commands.contains(&selected))
    {
        editor.selected_command = None;
    }
    editor_table(ui, editor, audit, &commands, registry);
    if commands.is_empty() {
        let words = if editor.context == ShortcutEditorContext::Problems {
            "No command has a problem."
        } else {
            "No command matches this search and context."
        };
        let t = Tokens::get(ui.ctx());
        ui.add_space(10.0);
        ui.horizontal(|ui| {
            ui.add_space(DIALOG_BODY_INSET);
            ui.label(
                egui::RichText::new(words)
                    .font(theme::sans(tokens::FS_1, FontWeight::Regular))
                    .color(t.color.text_faint),
            );
        });
    }
    // The window keeps its height however few rows the filter leaves.
    ui.add_space(ui.available_height().max(0.0));
}

fn editor_toolbar(ui: &mut Ui, editor: &mut ShortcutEditorState) {
    dialog_band(ui, |ui| {
        let search = search_field(
            ui,
            egui::Id::new("preferences.shortcuts.editor-search"),
            "Filter keyboard commands",
            "Command, context, or key\u{2026}",
            DIALOG_SEARCH_WIDTH,
            &mut editor.query,
        );
        if search.gained_focus() {
            cancel_capture(editor);
        }
        if search.changed() {
            ui.ctx().request_repaint();
        }

        let labels = ShortcutEditorContext::ALL
            .iter()
            .map(|context| context.label().to_owned())
            .collect::<Vec<_>>();
        if let Some(index) = select(
            ui,
            "preferences.shortcuts.editor-context",
            "Shortcut context",
            editor.context.label(),
            &labels,
            CONTEXT_SELECT_WIDTH,
        ) {
            editor.context = ShortcutEditorContext::ALL[index];
        }

        let reset = editor.selected_command.and_then(|command| {
            let draft = editor.draft.as_ref().expect("editor draft");
            let mut reset = draft.clone();
            reset.reset_command(command);
            (reset != *draft).then_some(reset)
        });
        let clicked = Button::new("Reset selected")
            .enabled(reset.is_some())
            .show(ui)
            .on_hover_text("Give the selected command the keys it came with.")
            .clicked();
        if clicked && let Some(reset) = reset {
            cancel_capture(editor);
            editor.draft = Some(reset);
            mark_editor_changed(editor);
        }
    });
}

/// What can be done at the end of a command's row about what is wrong with
/// its keys.
enum RowRemedy {
    /// Take the key from the other command.
    Take(CollidingKey, Vec<CommandPlatform>),
    /// Keep a key the browser never passes on, with no other key for it.
    KeepProtected,
}

/// What the last columns of a command's row say, and what its button does.
struct RowStatus {
    words: Cell,
    remedy: Option<(Cell, RowRemedy)>,
}

fn editor_table(
    ui: &mut Ui,
    editor: &mut ShortcutEditorState,
    audit: &ShortcutProfileAudit,
    commands: &[CommandKey],
    registry: &Registry,
) {
    let keys = commands
        .iter()
        .map(|command| RowKey::from(command.as_str()))
        .collect::<Vec<_>>();
    let mut table = std::mem::take(&mut editor.table);
    let selected = editor
        .selected_command
        .and_then(|selected| commands.iter().position(|command| *command == selected));
    match selected {
        Some(row) if table.selected_key() != keys.get(row) => {
            table.select(row, keys.get(row).cloned());
        }
        Some(_) => {}
        None => table.selection = None,
    }

    let mut statuses = commands
        .iter()
        .map(|command| row_status(ui.ctx(), editor, audit, *command, registry))
        .collect::<Vec<_>>();
    let edge = DIALOG_BODY_INSET - CELL_PAD;
    let mut columns = vec![
        Column::name("Command", 200.0 + edge),
        Column::words("Context", 104.0),
        Column::words("Primary key", KEY_COLUMN_WIDTH),
        Column::words("Alternate key", KEY_COLUMN_WIDTH),
        Column::reading("Status", 200.0),
    ];
    let remedies = statuses
        .iter()
        .filter_map(|status| status.remedy.as_ref().map(|(button, _)| button))
        .collect::<Vec<_>>();
    if remedies.is_empty() {
        columns.pop();
        columns.push(Column::reading("Status", 200.0 + edge));
    } else {
        let width = fitted_standard_width(ui, "", remedies);
        columns.push(Column::words("", width + edge).unsortable());
    }

    let shows = ui.is_enabled() && editor.focus_error.is_some();
    let ctx = ui.ctx().clone();
    let response = DataTable::new("Editable command bindings", &columns, commands.len())
        .state(&mut table)
        .keys(&keys)
        .standard_rows()
        .edge_inset(DIALOG_BODY_INSET)
        .ends_on_rule()
        .max_height(ui.available_height())
        .reveal_selection(shows)
        .focus(shows)
        .show(ui, |row| {
            let command = commands[row];
            let status = &statuses[row];
            let key = |slot| {
                key_cell(
                    &ctx,
                    editor,
                    ShortcutCaptureTarget { command, slot },
                    registry,
                )
            };
            let mut cells = vec![
                Cell::text(registry.label(command)),
                Cell::text(editor_context(command, registry).label()).secondary(),
                key(ShortcutBindingSlot::Primary),
                key(ShortcutBindingSlot::Alternate),
                status.words.clone(),
            ];
            if columns.len() > TAKE_COLUMN {
                cells.push(
                    status
                        .remedy
                        .as_ref()
                        .map_or_else(Cell::empty, |(button, _)| button.clone()),
                );
            }
            cells
        });
    if shows {
        editor.focus_error = None;
    }
    if response.selection_changed {
        editor.selected_command = table
            .selected_row()
            .and_then(|row| commands.get(row).copied());
        if editor
            .recording
            .is_some_and(|target| editor.selected_command != Some(target.command))
        {
            cancel_capture(editor);
        }
    }
    editor.table = table;

    let target = |(row, column): (usize, usize)| {
        let slot = match column {
            PRIMARY_COLUMN => ShortcutBindingSlot::Primary,
            ALTERNATE_COLUMN => ShortcutBindingSlot::Alternate,
            _ => return None,
        };
        let command = *commands.get(row)?;
        Some(ShortcutCaptureTarget { command, slot })
    };
    if let Some(target) = response.edit.and_then(target) {
        begin_capture(editor, target);
    }
    let Some(pressed) = response.pressed else {
        return;
    };
    if let Some(target) = target(pressed) {
        editor.selected_command = Some(target.command);
        let here = runtime_command_platform(ui.ctx());
        clear_capture(editor, target, here, registry);
    } else if let Some((_, remedy)) = statuses
        .get_mut(pressed.0)
        .and_then(|status| status.remedy.take())
    {
        editor.selected_command = commands.get(pressed.0).copied();
        apply_remedy(editor, commands[pressed.0], remedy, registry);
    }
}

fn apply_remedy(
    editor: &mut ShortcutEditorState,
    command: CommandKey,
    remedy: RowRemedy,
    registry: &Registry,
) {
    cancel_capture(editor);
    let draft = editor.draft.as_mut().expect("editor draft");
    let done = match remedy {
        RowRemedy::Take(other, platforms) => {
            draft.set_binding(registry, other.command, other.slot, platforms, None)
        }
        RowRemedy::KeepProtected => {
            draft.acknowledge_protected_override(command);
            Ok(())
        }
    };
    match done {
        Ok(()) => mark_editor_changed(editor),
        Err(error) => editor.error_summary = Some(error.to_string()),
    }
}

/// The key of a command in one slot. A click records another; its button
/// clears it.
fn key_cell(
    ctx: &Context,
    editor: &ShortcutEditorState,
    target: ShortcutCaptureTarget,
    registry: &Registry,
) -> Cell {
    let ShortcutCaptureTarget { command, slot } = target;
    if editor.recording == Some(target) {
        let words = match ShortcutSequence::new(editor.capture_strokes.clone()) {
            Ok(so_far) => format!("{}\u{2026}", so_far.display_label_for(ctx.os())),
            Err(_) => "Press the keys\u{2026}".to_owned(),
        };
        return Cell::text(words)
            .accented()
            .wash(Tokens::get(ctx).color.bg_inset);
    }
    let draft = editor.draft.as_ref().expect("editor draft");
    let here = runtime_command_platform(ctx);
    let label = registry.label(command);
    let kept = slot.label().to_lowercase();
    let named = format!("Record the {kept} key of {label}");
    let cell = match binding_for_slot(draft, command, slot, here, ctx.os(), registry) {
        Some(bound) => {
            Cell::code(bound).action(Icon::Close, format!("Clear the {kept} key of {label}"))
        }
        None => Cell::absent(),
    };
    cell.editable()
        .named(named)
        .hint("Click, then press the new keys.")
}

/// What a command's row says of its keys: how a recording ends, what is wrong
/// with them, or where alone they work. What keeps the profile from being
/// saved goes first.
fn row_status(
    ctx: &Context,
    editor: &ShortcutEditorState,
    audit: &ShortcutProfileAudit,
    command: CommandKey,
    registry: &Registry,
) -> RowStatus {
    let says = |words: Cell| RowStatus {
        words,
        remedy: None,
    };
    if editor
        .recording
        .is_some_and(|target| target.command == command)
    {
        return says(Cell::text(
            "Press Enter to finish, Backspace to clear or Escape to cancel.",
        ));
    }
    let concerning = |severity| {
        audit
            .issues()
            .iter()
            .find(|issue| issue.severity() == severity && issue.concerns(command))
    };
    let error = concerning(ShortcutProfileIssueSeverity::Error);
    let draft = editor.draft.as_ref().expect("editor draft");
    // A key the reader keeps although the browser never passes it on is
    // settled, and says nothing.
    let Some(issue) = error.or_else(|| {
        concerning(ShortcutProfileIssueSeverity::Warning)
            .filter(|issue| issue.code() != ShortcutProfileIssueCode::MissingBrowserAlternate)
    }) else {
        let here = runtime_command_platform(ctx);
        return says(match works_only_on(draft, command, here, registry) {
            Some(place) => Cell::text(place).secondary(),
            None => Cell::empty(),
        });
    };
    let mut remedy = None;
    let words = if let Some(collision) = issue.collision()
        && let Some(other) = collision.against(command)
    {
        let owner = registry.label(other.command);
        let key = other.sequence.display_label_for(ctx.os());
        remedy = Some((
            Cell::button(format!("Take {key}")).named(format!("Take {key} from {owner}")),
            RowRemedy::Take(other.clone(), issue.platforms().to_vec()),
        ));
        let own = collision.against(other.command).unwrap_or(other);
        let strokes = |key: &CollidingKey| key.sequence.strokes().len();
        match strokes(own).cmp(&strokes(other)) {
            std::cmp::Ordering::Equal => format!("{key} is used by {owner}"),
            std::cmp::Ordering::Less => format!(
                "{} begins {key}, the key of {owner}",
                own.sequence.display_label_for(ctx.os())
            ),
            std::cmp::Ordering::Greater => format!(
                "{} begins with {key}, the key of {owner}",
                own.sequence.display_label_for(ctx.os())
            ),
        }
    } else if issue.code() == ShortcutProfileIssueCode::MissingBrowserAlternate {
        if draft.policies().protected_shortcuts() == ProtectedShortcutPolicy::AllowWithConfirmation
        {
            let name = format!(
                "Keep the key of {} without an alternate",
                registry.label(command)
            );
            remedy = Some((
                Cell::button("Keep it").named(name),
                RowRemedy::KeepProtected,
            ));
        }
        "The browser keeps this key. Record an alternate.".to_owned()
    } else if is_unreadable(issue.code()) {
        "RSpice cannot read this key".to_owned()
    } else {
        issue.message().to_owned()
    };
    let words = if error.is_some() {
        Cell::problem(words, Problem::Failure)
    } else {
        Cell::text(words).secondary()
    };
    RowStatus { words, remedy }
}

/// The row the reader edited stays where it is, whatever the edit has put it
/// in the way of: the row and the footer say so.
fn mark_editor_changed(editor: &mut ShortcutEditorState) {
    editor.dirty = editor.draft != editor.original;
    editor.discard_confirmation = false;
    editor.repair_receipt = None;
    editor.error_summary = None;
}

/// Bring the first key that keeps the profile from being saved into view. The
/// filter stays where it shows that row.
pub fn show_first_error(ctx: &Context, editor: &mut ShortcutEditorState, registry: &Registry) {
    let audit = editor.draft.as_ref().expect("editor draft").audit(registry);
    editor.focus_error = first_error_target(&audit, registry);
    let Some(ShortcutCaptureTarget { command, .. }) = editor.focus_error else {
        return;
    };
    editor.selected_command = Some(command);
    let here = runtime_command_platform(ctx);
    if !filtered_commands(editor, here, ctx.os(), registry).contains(&command) {
        editor.query.clear();
        editor.context = editor_context(command, registry);
    }
}

/// The command the editor leaves out: Command reference, which lists the
/// bindings the editor edits.
pub(crate) const COMMAND_REFERENCE: CommandKey = CommandKey::new("command-reference");

/// Whether a reader on `here` is shown the keys bound on `platform`: a
/// Mac's keyboard has keys of its own, so its keys are shown on one and the
/// other platforms' elsewhere.
fn is_shown(here: CommandPlatform, platform: CommandPlatform) -> bool {
    platform.is_mac() == here.is_mac()
}

pub fn filtered_commands(
    editor: &ShortcutEditorState,
    here: CommandPlatform,
    operating_system: egui::os::OperatingSystem,
    registry: &Registry,
) -> Vec<CommandKey> {
    let query = editor.query.trim().to_lowercase();
    let problems = (editor.context == ShortcutEditorContext::Problems)
        .then(|| editor.draft.as_ref().expect("editor draft").audit(registry));
    registry
        .commands()
        .iter()
        .copied()
        .filter(|command| *command != COMMAND_REFERENCE)
        .filter(|command| match &problems {
            // The row the reader puts right stays until they leave it.
            Some(audit) => {
                editor.selected_command == Some(*command)
                    || audit.issues().iter().any(|issue| {
                        issue.severity() == ShortcutProfileIssueSeverity::Error
                            && issue.concerns(*command)
                    })
            }
            None => context_matches(*command, editor.context, registry),
        })
        .filter(|command| {
            if query.is_empty() {
                return true;
            }
            let bindings = editor
                .draft
                .as_ref()
                .expect("editor draft")
                .resolved_bindings(registry, *command)
                .into_iter()
                .filter(|binding| {
                    binding
                        .platforms()
                        .iter()
                        .any(|platform| is_shown(here, *platform))
                })
                .map(|binding| binding.sequence().display_label_for(operating_system))
                .collect::<Vec<_>>()
                .join(" ");
            format!(
                "{} {} {} {}",
                registry.label(*command),
                editor_context(*command, registry).label(),
                command.as_str(),
                bindings
            )
            .to_lowercase()
            .contains(&query)
        })
        .collect()
}

/// The editor's context filter a command lists under; a key no command
/// declares lists with the global ones.
pub fn editor_context(command: CommandKey, registry: &Registry) -> ShortcutEditorContext {
    match registry.context(command) {
        Some(
            ShortcutContext::EditContext
            | ShortcutContext::EngineeringCanvas
            | ShortcutContext::SymbolCanvas
            | ShortcutContext::DrawingCanvas
            | ShortcutContext::DesignWorkspace,
        ) => ShortcutEditorContext::Schematic,
        Some(ShortcutContext::SimulationWorkspace) => ShortcutEditorContext::Simulation,
        Some(ShortcutContext::ResultsWorkspace) => ShortcutEditorContext::Results,
        Some(ShortcutContext::VerificationWorkspace | ShortcutContext::ViolationNavigation) => {
            ShortcutEditorContext::Verification
        }
        Some(ShortcutContext::ModelsWorkspace) => ShortcutEditorContext::Models,
        Some(
            ShortcutContext::Global
            | ShortcutContext::ApplicationChrome
            | ShortcutContext::RunnableProject,
        )
        | None => ShortcutEditorContext::Global,
        Some(ShortcutContext::SourceEditor) => ShortcutEditorContext::SourceEditor,
    }
}

fn context_matches(
    command: CommandKey,
    filter: ShortcutEditorContext,
    registry: &Registry,
) -> bool {
    filter == ShortcutEditorContext::All || editor_context(command, registry) == filter
}

/// The key in `slot` a reader on `here` presses, or, where the slot has none
/// there, those of the other platforms it is shown the keys of.
pub fn binding_for_slot(
    profile: &ShortcutPreferences,
    command: CommandKey,
    slot: ShortcutBindingSlot,
    here: CommandPlatform,
    operating_system: egui::os::OperatingSystem,
    registry: &Registry,
) -> Option<String> {
    let mut bindings = profile.resolved_bindings(registry, command);
    bindings.retain(|binding| {
        let mut platforms = binding.platforms().iter();
        binding.slot() == slot && platforms.any(|platform| is_shown(here, *platform))
    });
    if bindings.iter().any(|binding| binding.supports(here)) {
        bindings.retain(|binding| binding.supports(here));
    }
    let mut labels = bindings
        .iter()
        .map(|binding| binding.sequence().display_label_for(operating_system))
        .collect::<Vec<_>>();
    labels.dedup();
    (!labels.is_empty()).then(|| labels.join(" / "))
}

/// Where the command's keys work, when that is not everywhere a reader on
/// `here` may run RSpice.
fn works_only_on(
    profile: &ShortcutPreferences,
    command: CommandKey,
    here: CommandPlatform,
    registry: &Registry,
) -> Option<&'static str> {
    let bindings = profile.resolved_bindings(registry, command);
    let works = |on: fn(CommandPlatform) -> bool| {
        CommandPlatform::ALL
            .into_iter()
            .filter(|platform| is_shown(here, *platform) && on(*platform))
            .any(|platform| bindings.iter().any(|binding| binding.supports(platform)))
    };
    match (
        works(CommandPlatform::is_desktop),
        works(CommandPlatform::is_browser),
    ) {
        (true, false) => Some("Works in the desktop application only"),
        (false, true) => Some("Works in a browser only"),
        _ => None,
    }
}

pub fn repair_invalid_entries(editor: &mut ShortcutEditorState, registry: &Registry) {
    let removed = editor
        .draft
        .as_mut()
        .expect("editor draft")
        .remove_blocking_invalid_entries(registry);
    mark_editor_changed(editor);
    editor.repair_receipt = Some(match removed.as_slice() {
        [] => "Nothing was removed from the profile.".to_owned(),
        [one] => format!("Removed one entry from the profile: {one}."),
        removed => format!(
            "Removed {} entries from the profile: {}.",
            removed.len(),
            removed.join(", ")
        ),
    });
}

fn blocking_issue_count(audit: &ShortcutProfileAudit) -> usize {
    audit
        .issues()
        .iter()
        .filter(|issue| issue.severity() == ShortcutProfileIssueSeverity::Error)
        .count()
}

pub fn commit_editor(ctx: &Context, state: &mut PreferencesDialogs<'_>) {
    let audit = state
        .shortcut_editor
        .draft
        .as_ref()
        .expect("editor draft")
        .audit(state.commands);
    if !audit.is_valid() {
        show_first_error(ctx, state.shortcut_editor, state.commands);
        return;
    }
    let draft = state
        .shortcut_editor
        .draft
        .as_ref()
        .cloned()
        .expect("editor draft");
    let mut candidate = state.model.preferences.shortcut_profiles().clone();
    if let Err(error) = candidate.replace_active(draft) {
        // The editor stays open and states the refusal in place.
        state.shortcut_editor.error_summary =
            Some(format!("Shortcut profile was not saved: {error}"));
        return;
    }
    if state.shortcut_library_publication_continuation.is_some() {
        state.complete_shortcut_library_publication(
            super::ShortcutLibraryPublicationContinuation::Editor,
            Err("another shortcut-library publication is awaiting acknowledgement".to_owned()),
        );
        return;
    }
    let published = state
        .shortcut_library_parts()
        .publish_shortcut_library_candidate(&candidate, ctx);
    match published {
        Ok(super::ShortcutLibraryPublication::Published) => state
            .complete_shortcut_library_publication(
                super::ShortcutLibraryPublicationContinuation::Editor,
                Ok(()),
            ),
        Ok(super::ShortcutLibraryPublication::Pending) => {
            state.shortcut_editor.persistence_pending = true;
            *state.shortcut_library_publication_continuation =
                Some(super::ShortcutLibraryPublicationContinuation::Editor);
        }
        Err(error) => state.complete_shortcut_library_publication(
            super::ShortcutLibraryPublicationContinuation::Editor,
            Err(error),
        ),
    }
}

fn first_error_target(
    audit: &ShortcutProfileAudit,
    registry: &Registry,
) -> Option<ShortcutCaptureTarget> {
    audit
        .issues()
        .iter()
        .find(|issue| issue.severity() == ShortcutProfileIssueSeverity::Error)
        .and_then(|issue| {
            let command = registry.resolve(issue.command_id()?.as_str())?;
            Some(ShortcutCaptureTarget {
                command,
                slot: issue.slot().unwrap_or(ShortcutBindingSlot::Primary),
            })
        })
}

fn request_editor_cancel(state: &mut PreferencesDialogs<'_>) {
    cancel_capture(state.shortcut_editor);
    if state.shortcut_editor.dirty && !state.shortcut_editor.discard_confirmation {
        state.shortcut_editor.discard_confirmation = true;
    } else {
        state.shortcut_editor.close_and_discard();
    }
}
