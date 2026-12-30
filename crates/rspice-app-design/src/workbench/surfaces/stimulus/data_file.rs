//! The two shapes read from a file: a `PWL FILE` table and a wave file.
//!
//! Both keep the file's bytes in the stimulus. The panel names the file
//! stored, takes another through Import, and holds what the line takes
//! beside the file: the loader's delay, repeat and scaling for a table, the
//! channel for a recording. Import reads the picked bytes,
//! so it works the same on the desktop and in the browser, and what the bytes
//! are decides the type: a WAV recording makes a wave file, text a table.

use egui::Ui;

use crate::simulation::table_route::{Recording, recording};
use crate::state::PropertyDefinition;
use crate::state::stimulus_library::definition::{
    StimulusFamily, StimulusId, StoredDataFile, WAVE_CHANNEL,
};
use crate::ui::tokens::SP_4;
use crate::workbench::MessageId;
use crate::workbench::design::DesignFeature;
use crate::workbench::framework::feature::Cx;
use crate::workbench::localization::MessageCatalog;
use rspice_app_services::io::file_exchange::{self, FileKind};
use rspice_ui_kit::panels::inspector::muted_inspector_copy;
use rspice_ui_kit::widgets::{Button, Problem};

use super::super::super::design_system::{
    Fact, fact_row_wrapped_on, fact_rows_on, property_row_combo_labelled,
};
use super::settings::{Columns, field_rows, value_row};
use super::{Stage, StageAction, Subject};

/// The sheet's field that names the file.
pub(super) const FILE_FIELD: &str = "file";

/// The picker that reads a file into the stimulus on screen.
const IMPORT_ID: &str = "workbench.stimulus.import";

pub(crate) use crate::workbench::app::actions::stimulus::ImportInto;

/// What a point-table file is offered as in the picker.
const POINT_TABLE_FILE: FileKind = FileKind {
    label: "Point table",
    extensions: &["csv", "txt", "tsv"],
    subject: "The point table",
    fallback_name: "points.csv",
};

/// What a data file is offered as in the picker: a table or a recording.
const DATA_FILE: FileKind = FileKind {
    label: "Waveform data",
    extensions: &["csv", "wav", "txt", "tsv"],
    subject: "The data file",
    fallback_name: "data.csv",
};

/// Open the picker for a file to read into `stimulus`.
pub(super) fn open_import(ui: &Ui, stimulus: StimulusId, into: ImportInto) -> Result<(), String> {
    let kind = match into {
        ImportInto::Points => POINT_TABLE_FILE,
        ImportInto::File => DATA_FILE,
    };
    file_exchange::pick_binary_file(
        ui.ctx(),
        egui::Id::new(IMPORT_ID),
        kind,
        crate::simulation::table_route::data_file_limit(),
    )?;
    ui.data_mut(|data| data.insert_temp(egui::Id::new((IMPORT_ID, "owner")), (stimulus, into)));
    Ok(())
}

/// The file the picker has picked, once it has, for the stimulus it was
/// opened for: an import for a stimulus no longer on screen is dropped, and
/// one for a stimulus whose type has changed since is refused, saying so.
pub(super) fn collect_import(
    ui: &Ui,
    cx: &Cx<'_, DesignFeature>,
    stage: &Stage,
    actions: &mut Vec<StageAction>,
) {
    let Some(outcome) = file_exchange::take_picked_binary(ui.ctx(), egui::Id::new(IMPORT_ID))
    else {
        return;
    };
    let owner_id = egui::Id::new((IMPORT_ID, "owner"));
    let owner = ui.data_mut(|data| {
        let owner = data.get_temp::<(StimulusId, ImportInto)>(owner_id);
        data.remove::<(StimulusId, ImportInto)>(owner_id);
        owner
    });
    let Some((_, into)) = owner.filter(|(stimulus, _)| *stimulus == stage.held.id()) else {
        return;
    };
    match outcome {
        // The browser's picker answers while the page goes on, so the type
        // may have changed while the file was being chosen.
        Ok(Some(file)) if !into.takes(stage.held.family()) => {
            actions.push(StageAction::Refused {
                title: FILE_NOT_IMPORTED,
                reason: cx.wb.messages().format(
                    MessageId::StimulusImportTypeChanged,
                    &[("name", file.name())],
                ),
            });
        }
        Ok(Some(file)) => actions.push(StageAction::Imported { into, file }),
        Ok(None) => {}
        Err(reason) => actions.push(StageAction::Refused {
            title: FILE_NOT_IMPORTED,
            reason,
        }),
    }
}

/// The title of the notice an import that took nothing raises.
pub(super) const FILE_NOT_IMPORTED: &str = "File not imported";

/// The stored file the line reads, if the stimulus stores the one it names.
fn stored(subject: &Subject) -> Option<&StoredDataFile> {
    let reference = subject.working.file_reference();
    subject
        .working
        .data_file
        .as_ref()
        .filter(|file| file.is_for(&reference))
}

/// The labels of the rows a file's section states beside its fields.
pub(super) fn fact_labels(family: StimulusFamily, messages: MessageCatalog) -> Vec<String> {
    let labels: &[MessageId] = match family {
        StimulusFamily::PwlFile => &[MessageId::StimulusStoredFile],
        StimulusFamily::WaveFile => &[
            MessageId::StimulusStoredFile,
            MessageId::StimulusRecording,
            MessageId::StimulusChannel,
        ],
        _ => &[],
    };
    labels.iter().map(|label| messages.text(*label)).collect()
}

/// The file stored, and under it the button that takes another.
fn stored_file(
    ui: &mut Ui,
    cx: &Cx<'_, DesignFeature>,
    subject: &Subject,
    columns: Columns,
    actions: &mut Vec<StageAction>,
) {
    let messages = cx.wb.messages();
    let label = messages.text(MessageId::StimulusStoredFile);
    match (stored(subject), subject.working.data_file.as_ref()) {
        (Some(file), _) => {
            let _ = fact_rows_on(ui, &[Fact::code(&label, file.file_name())], columns.label);
        }
        // The stored bytes are for the file they were imported as: a line
        // that names another file never reads them, and the row says so
        // rather than offering them as this file's data.
        (None, Some(file)) => {
            let unread = messages.format(
                MessageId::StimulusStoredForAnotherFile,
                &[("name", file.file_name())],
            );
            fact_row_wrapped_on(ui, &Fact::new(&label, &unread), columns.label);
        }
        (None, None) => {
            let none = messages.text(MessageId::StimulusNoFileStored);
            let _ = fact_rows_on(ui, &[Fact::new(&label, &none)], columns.label);
        }
    }
    if subject.read_only {
        return;
    }
    ui.add_space(SP_4);
    if Button::new(&messages.text(MessageId::StimulusImportFile))
        .width(ui.available_width())
        .show(ui)
        .clicked()
        && let Err(reason) = open_import(ui, subject.held.id(), ImportInto::File)
    {
        actions.push(StageAction::Refused {
            title: FILE_NOT_IMPORTED,
            reason,
        });
    }
    ui.add_space(SP_4);
}

/// The measured-table shape: the file, then the loader's delay, repeat and
/// scaling.
pub(super) fn file_editor(
    ui: &mut Ui,
    cx: &Cx<'_, DesignFeature>,
    subject: &Subject,
    columns: Columns,
    fields: &[&PropertyDefinition],
    actions: &mut Vec<StageAction>,
) {
    let (file, loader): (Vec<_>, Vec<_>) = fields
        .iter()
        .partition(|definition| definition.name == FILE_FIELD);
    field_rows(ui, cx, subject, columns, &file, actions);
    stored_file(ui, cx, subject, columns, actions);
    field_rows(ui, cx, subject, columns, &loader, actions);
    muted_inspector_copy(ui, &cx.wb.messages().text(MessageId::StimulusStoredNote));
}

/// What the stored recording holds, read once for each recording stored.
fn recording_of(ui: &Ui, subject: &Subject) -> Option<Result<Recording, String>> {
    let file = stored(subject)?;
    let id = egui::Id::new((IMPORT_ID, "recording", subject.held.id()));
    let fingerprint = file.fingerprint();
    if let Some((held, read)) = ui.data(|data| {
        data.get_temp::<(
            rspice_design_model::primitives::ContentDigest,
            Result<Recording, String>,
        )>(id)
    }) && held == fingerprint
    {
        return Some(read);
    }
    let read = recording(file.bytes());
    ui.data_mut(|data| data.insert_temp(id, (fingerprint, read.clone())));
    Some(read)
}

/// The recording's facts, as one line: its rate, depth, channels and length.
fn recording_facts(cx: &Cx<'_, DesignFeature>, recording: Recording) -> String {
    let messages = cx.wb.messages();
    let engineering = |value: f64, unit: &str| {
        crate::ui::plot::tick_with_unit(&crate::state::format_engineering_display(value), unit)
    };
    messages.format(
        MessageId::StimulusRecordingFacts,
        &[
            ("rate", &engineering(f64::from(recording.sample_rate), "Hz")),
            ("bits", &recording.bits.to_string()),
            (
                "channels",
                &match recording.channels {
                    1 => messages.text(MessageId::StimulusOneChannel),
                    count => messages.format(
                        MessageId::StimulusChannels,
                        &[("count", &count.to_string())],
                    ),
                },
            ),
            ("length", &engineering(recording.seconds(), "s")),
        ],
    )
}

/// The wave-file shape: the stored recording and what it holds, and the
/// channel the source plays, chosen from the channels the recording has so it
/// cannot name one it lacks.
pub(super) fn wave_editor(
    ui: &mut Ui,
    cx: &Cx<'_, DesignFeature>,
    subject: &Subject,
    columns: Columns,
    fields: &[&PropertyDefinition],
    actions: &mut Vec<StageAction>,
) {
    let messages = cx.wb.messages();
    let recording = recording_of(ui, subject);
    field_rows(ui, cx, subject, columns, fields, actions);
    stored_file(ui, cx, subject, columns, actions);
    let (value, problem) = match &recording {
        Some(Ok(recording)) => (recording_facts(cx, *recording), None),
        Some(Err(reason)) => (reason.clone(), Some(Problem::Failure)),
        None => (messages.text(MessageId::StimulusNoRecording), None),
    };
    fact_row_wrapped_on(
        ui,
        &Fact {
            problem,
            ..Fact::new(&messages.text(MessageId::StimulusRecording), &value)
        },
        columns.label,
    );
    let current = subject.field(WAVE_CHANNEL).trim().to_owned();
    let channels = match &recording {
        Some(Ok(recording)) if !subject.read_only => recording.channels,
        _ => 0,
    };
    let mut choices = (0..channels)
        .map(|channel| {
            let named = match (channels, channel) {
                (2, 0) => messages.text(MessageId::StimulusChannelLeft),
                (2, _) => messages.text(MessageId::StimulusChannelRight),
                _ => channel.to_string(),
            };
            (channel.to_string(), named)
        })
        .collect::<Vec<_>>();
    if choices.is_empty() {
        // Nothing to choose from: the channel the line names, as a fact.
        choices.push((current.clone(), current.clone()));
    }
    let mut selected = current.clone();
    let (picked, _) = value_row(ui, columns, "workbench.stimulus.wave.channel.row", |ui| {
        property_row_combo_labelled(
            ui,
            &messages.text(MessageId::StimulusChannel),
            "workbench.stimulus.wave.channel",
            &mut selected,
            &choices,
            channels > 0,
            columns.label,
        )
    });
    if picked && selected != current {
        actions.push(StageAction::CommitField {
            field: WAVE_CHANNEL.to_owned(),
            value: selected,
        });
    }
    muted_inspector_copy(ui, &messages.text(MessageId::StimulusWaveNote));
}
