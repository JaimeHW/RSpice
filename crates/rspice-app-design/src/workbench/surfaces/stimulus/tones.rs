//! A multi-tone sine's added tones: a table of amplitude, frequency and phase,
//! one row per tone, under the base sine's fields.
//!
//! The base sine is the first tone and its fields stay in the rows above, so
//! the table holds the tones added to it. Like the PWL table it is a view of
//! the authored text, edited value by value: a frequency typed as `2Meg`
//! stays `2Meg`. Each cell is a field of its own, `tones.<slot>`, three slots
//! to a tone. The table is the one Component Properties edits added tones in
//! ([`rspice_schematic_editor::tones_table`]).

use egui::{Ui, UiBuilder};
use rspice_schematic_editor::tones_table::{ToneTable, ToneTableEvent, ToneTableWords};

use crate::state::property_types::tones_table;
use crate::state::property_types::{tone_frequency_refused, tones_text};
use crate::workbench::MessageId;
use crate::workbench::design::DesignFeature;
use crate::workbench::framework::feature::Cx;
use crate::workbench::localization::MessageCatalog;
use crate::workbench::state::{TONES_FIELD, tone_slot};

use super::super::super::design_system::{field_refusal, field_warning, panel_bleed};
use super::settings::quantity_unit;
use super::{Severity, StageAction, Subject};

/// The table's words, in the workbench's language.
struct Words(MessageCatalog);

impl ToneTableWords for Words {
    fn title(&self, tones: usize) -> String {
        self.0
            .format(MessageId::StimulusTones, &[("count", &tones.to_string())])
    }

    fn add(&self) -> String {
        self.0.text(MessageId::StimulusToneAdd)
    }

    fn column(&self, column: usize) -> String {
        self.0.text(match column {
            0 => MessageId::StimulusToneAmplitude,
            1 => MessageId::StimulusToneFrequency,
            _ => MessageId::StimulusTonePhase,
        })
    }

    fn cell(&self, head: &str, tone: usize) -> String {
        self.0.format(
            MessageId::StimulusToneCellOf,
            &[("column", head), ("index", &tone.to_string())],
        )
    }

    fn row(&self, tone: usize, [amplitude, frequency, phase]: [&str; 3]) -> String {
        self.0.format(
            MessageId::StimulusToneRow,
            &[
                ("index", &tone.to_string()),
                ("amplitude", amplitude),
                ("frequency", frequency),
                ("phase", phase),
            ],
        )
    }

    fn remove(&self, tone: usize) -> String {
        self.0.format(
            MessageId::StimulusToneRemove,
            &[("index", &tone.to_string())],
        )
    }
}

/// The added tones table.
pub(super) fn tones_editor(
    ui: &mut Ui,
    cx: &Cx<'_, DesignFeature>,
    subject: &Subject,
    actions: &mut Vec<StageAction>,
) {
    let words = Words(cx.wb.messages());
    let rows = tones_table(&subject.field(TONES_FIELD));
    let kind = subject.working.kind();
    let component_type = subject.working.component_type();
    let cell_field = |slot: usize| format!("{TONES_FIELD}.{slot}");
    // What a cell left refused keeps showing, with its reason under the table.
    let shown = |slot: usize| {
        let field = cell_field(slot);
        (subject.editing_field.as_deref() == Some(field.as_str()))
            .then(|| {
                cx.state
                    .stimulus_editor
                    .field_text(subject.held.id(), &field)
                    .map(str::to_owned)
            })
            .flatten()
    };
    // A cell's own text the field refuses, or a frequency the tones refuse:
    // missing from its tone, or not greater than 0. The tones' contract states
    // the second under the table; the outline says which cell it means.
    let refused = |slot: usize, text: &str| {
        subject
            .field_findings(&cell_field(slot))
            .any(|finding| finding.blocking())
            || (slot % 3 == 1 && (text.trim().is_empty() || tone_frequency_refused(text)))
    };
    // The table keeps the panel's inset itself, so it is given the panel's
    // whole width.
    let given = ui.available_rect_before_wrap();
    let mut across = ui.new_child(
        UiBuilder::new()
            .id_salt("workbench.stimulus.tones")
            .max_rect(panel_bleed(ui, given))
            .layout(egui::Layout::top_down(egui::Align::Min)),
    );
    let events = ToneTable::new(
        "workbench.stimulus.tones",
        &rows,
        quantity_unit(kind),
        &words,
    )
    .read_only(subject.read_only)
    .every_row()
    .show(&mut across, &shown, &refused, &mut |response| {
        crate::workbench::app_state::report_escape_owner(response);
    });
    let height = across.min_rect().height();
    ui.advance_cursor_after_rect(egui::Rect::from_min_size(
        given.min,
        egui::vec2(given.width(), height),
    ));
    // Add and Remove rewrite the table, so they go after every cell: a cell
    // left by the same press is committed into the table it was typed into,
    // not into whichever tone holds its slot once the rows have moved.
    let mut trailing = Vec::new();
    for event in events {
        match event {
            ToneTableEvent::Typed { slot, text } => actions.push(StageAction::TypeField {
                field: cell_field(slot),
                value: text,
            }),
            ToneTableEvent::Left { escaped: true, .. } => actions.push(StageAction::CancelField),
            ToneTableEvent::Left { slot, text, .. } => actions.push(StageAction::CommitField {
                field: cell_field(slot),
                value: text,
            }),
            ToneTableEvent::Add => {
                let mut next = rows.clone();
                if let Some(tone) =
                    rspice_design::stimulus_library::defaults::new_tone(component_type)
                {
                    next.push(tone.map(str::to_owned));
                }
                trailing.push(commit_tones(&next));
            }
            ToneTableEvent::Remove(index) => {
                let mut next = rows.clone();
                if index < next.len() {
                    next.remove(index);
                }
                trailing.push(commit_tones(&next));
            }
            // The stimulus table offers no Paste press.
            ToneTableEvent::Paste(_) => {}
        }
    }
    match problem(subject) {
        Some((Severity::Error, text)) => field_refusal(ui, Some(&text)),
        Some((_, text)) => field_warning(ui, &text),
        None => {}
    }
    actions.append(&mut trailing);
}

fn commit_tones(rows: &[[String; 3]]) -> StageAction {
    StageAction::CommitField {
        field: TONES_FIELD.to_owned(),
        value: tones_text(rows),
    }
}

/// What the tones, or one cell of them, have to say that is not a plain
/// note: a refusal or a warning, stated under the table.
fn problem(subject: &Subject) -> Option<(Severity, String)> {
    subject
        .findings
        .iter()
        .filter(|finding| {
            finding
                .field
                .as_deref()
                .is_some_and(|field| field == TONES_FIELD || tone_slot(field).is_some())
        })
        .filter(|finding| finding.severity != Severity::Note)
        .max_by_key(|finding| finding.blocking())
        .map(|finding| (finding.severity, finding.message.clone()))
}
