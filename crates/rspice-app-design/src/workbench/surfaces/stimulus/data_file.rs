//! The two shapes read from a file: a `PWL FILE` table and a wave file.
//!
//! Both keep the file's bytes in the stimulus. The form says which file is
//! stored and how large it is, takes another through Import, and holds what
//! the line takes beside the file: the loader's delay, repeat and scaling
//! for a table, the channel for a recording. Import reads the picked bytes,
//! so it works the same on the desktop and in the browser, and what the bytes
//! are decides the type: a WAV recording makes a wave file, text a table.

use egui::Ui;

use crate::simulation::table_route::{Recording, recording};
use crate::state::PropertySheet;
use crate::state::stimulus_library::definition::{
    StimulusFamily, StimulusId, StoredDataFile, WAVE_CHANNEL,
};
use crate::ui::theme::{self, FontWeight};
use crate::ui::tokens::{self, Tokens};
use crate::workbench::MessageId;
use crate::workbench::design::DesignFeature;
use crate::workbench::framework::feature::Cx;
use crate::workbench::state::read_field;
use rspice_app_services::io::file_exchange::{self, FileKind};
use rspice_ui_kit::widgets::Problem;

use super::super::super::design_system::{
    Fact, WorkbenchIcon, fact_rows_on, labeled_icon_button_sized, property_row_combo_labelled,
};
use super::program::{field_grid, grid_height, note, note_height, row_pitch, shape_fields};
use super::{Stage, StageAction};

/// The picker that reads a file into the stimulus on screen.
const IMPORT_ID: &str = "workbench.stimulus.import";
/// Height of the bar over a file form.
const ROW_HEIGHT: f32 = 24.0;
/// Inset of the bar's words from the column's edge, a property row's label's.
const INSET: f32 = 10.0;
/// Air between a label and its value, the field grid's.
const LABEL_AIR: f32 = 6.0;

/// Where a picked file goes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum ImportInto {
    /// Read as two columns into the point table.
    Points,
    /// Kept as the stimulus's data file.
    File,
}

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
    file_exchange::open_binary_file(
        ui.ctx(),
        egui::Id::new(IMPORT_ID),
        kind,
        crate::simulation::table_route::data_file_limit(),
    )?;
    ui.data_mut(|data| data.insert_temp(egui::Id::new((IMPORT_ID, "owner")), (stimulus, into)));
    Ok(())
}

/// The file the picker has read, once it has, for the stimulus it was opened
/// for: an import for a stimulus no longer on screen is dropped, and one for
/// a stimulus whose type has changed since is refused, saying so.
pub(super) fn collect_import(
    ui: &Ui,
    cx: &Cx<'_, DesignFeature>,
    stage: &Stage,
    actions: &mut Vec<StageAction>,
) {
    let Some(outcome) = file_exchange::take_opened_binary(ui.ctx(), egui::Id::new(IMPORT_ID))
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
        Ok(Some(file)) if !takes(into, stage.held.family()) => {
            actions.push(StageAction::Refused(cx.wb.messages().format(
                MessageId::StimulusImportTypeChanged,
                &[("name", &file.name)],
            )));
        }
        Ok(Some(file)) => actions.push(StageAction::Imported {
            into,
            name: file.name,
            bytes: file.bytes,
        }),
        Ok(None) => {}
        Err(refusal) => actions.push(StageAction::Refused(refusal)),
    }
}

/// Whether a stimulus of this type takes a file picked for `into`: a point
/// table goes into a PWL shape, and a data file into a shape that reads one.
/// The browser's picker answers while the page goes on, so the type may have
/// changed while the file was being chosen.
fn takes(into: ImportInto, family: StimulusFamily) -> bool {
    match into {
        ImportInto::Points => family == StimulusFamily::Pwl,
        ImportInto::File => matches!(family, StimulusFamily::PwlFile | StimulusFamily::WaveFile),
    }
}

/// A file's size as a reader reads one: bytes, kilobytes or megabytes.
fn size_text(bytes: usize) -> String {
    let bytes = bytes as f64;
    if bytes < 1e3 {
        format!("{bytes} B")
    } else if bytes < 1e6 {
        format!("{:.1} kB", bytes / 1e3)
    } else {
        format!("{:.1} MB", bytes / 1e6)
    }
}

/// The stored file the line reads, if the stimulus stores the one it names.
fn stored(stage: &Stage) -> Option<&StoredDataFile> {
    let reference = stage.working.file_reference();
    stage
        .working
        .data_file
        .as_ref()
        .filter(|file| file.is_for(&reference))
}

/// The bar over a file form: what is stored, and Import.
fn file_bar(
    ui: &mut Ui,
    cx: &Cx<'_, DesignFeature>,
    stage: &Stage,
    actions: &mut Vec<StageAction>,
) {
    let messages = cx.wb.messages();
    let palette = Tokens::get(ui.ctx()).color;
    // The stored bytes are for the file they were imported as: a line that
    // names another file never reads them, and the bar says so rather than
    // offering them as this file's data.
    let shown = match (stored(stage), stage.working.data_file.as_ref()) {
        (Some(file), _) => messages.format(
            MessageId::StimulusStoredFileDetail,
            &[
                ("name", file.file_name()),
                ("size", &size_text(file.bytes().len())),
            ],
        ),
        (None, Some(file)) => messages.format(
            MessageId::StimulusStoredForAnotherFile,
            &[("name", file.file_name())],
        ),
        (None, None) => messages.text(MessageId::StimulusNoFileStored),
    };
    let mut trailing = Vec::new();
    super::split_row(
        ui,
        ROW_HEIGHT,
        if stage.read_only { 0.0 } else { 134.0 },
        |ui| {
            ui.add_space(INSET);
            ui.add(
                egui::Label::new(
                    egui::RichText::new(shown)
                        .font(theme::mono(tokens::FS_0, FontWeight::Regular))
                        .color(palette.text_dim),
                )
                .truncate(),
            );
        },
        |ui| {
            if stage.read_only {
                return;
            }
            ui.add_space(INSET);
            if labeled_icon_button_sized(
                ui,
                WorkbenchIcon::Folder,
                &messages.text(MessageId::StimulusImportFile),
                false,
                112.0,
                22.0,
            )
            .clicked()
                && let Err(refusal) = open_import(ui, stage.held.id(), ImportInto::File)
            {
                trailing.push(StageAction::Refused(refusal));
            }
        },
    );
    actions.append(&mut trailing);
}

/// The measured-table shape.
pub(super) fn file_editor(
    ui: &mut Ui,
    cx: &Cx<'_, DesignFeature>,
    stage: &Stage,
    sheet: &PropertySheet,
    actions: &mut Vec<StageAction>,
) {
    file_bar(ui, cx, stage, actions);
    field_grid(ui, cx, stage, &shape_fields(sheet, stage), actions);
    note(ui, &cx.wb.messages().text(MessageId::StimulusStoredNote));
}

/// What [`file_editor`] will take in a column `width` wide.
pub(super) fn file_height(
    ui: &Ui,
    cx: &Cx<'_, DesignFeature>,
    stage: &Stage,
    sheet: &PropertySheet,
    width: f32,
) -> f32 {
    ROW_HEIGHT
        + grid_height(ui, &shape_fields(sheet, stage), width)
        + note_height(
            ui,
            &cx.wb.messages().text(MessageId::StimulusStoredNote),
            width,
        )
}

/// What the stored recording holds, read once for each recording stored.
fn recording_of(ui: &Ui, stage: &Stage) -> Option<Result<Recording, String>> {
    let file = stored(stage)?;
    let id = egui::Id::new((IMPORT_ID, "recording", stage.held.id()));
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
    stage: &Stage,
    sheet: &PropertySheet,
    actions: &mut Vec<StageAction>,
) {
    let messages = cx.wb.messages();
    let recording = recording_of(ui, stage);
    file_bar(ui, cx, stage, actions);
    let file = sheet.get("file").into_iter().collect::<Vec<_>>();
    field_grid(ui, cx, stage, &file, actions);
    // The recording's and the channel's values start where the data file's
    // does.
    let holds = messages.text(MessageId::StimulusRecording);
    let label = messages.text(MessageId::StimulusChannel);
    let file_label = sheet.get("file").map_or_else(String::new, |file| {
        if file.required {
            format!("{} *", file.display_name)
        } else {
            file.display_name.clone()
        }
    });
    let label_width = [holds.as_str(), label.as_str(), file_label.as_str()]
        .into_iter()
        .map(|words| {
            ui.painter()
                .layout_no_wrap(
                    words.to_owned(),
                    theme::sans(tokens::FS_0, FontWeight::Regular),
                    egui::Color32::PLACEHOLDER,
                )
                .size()
                .x
        })
        .fold(0.0_f32, f32::max)
        + LABEL_AIR;
    let (value, problem) = match &recording {
        Some(Ok(recording)) => (recording_facts(cx, *recording), None),
        Some(Err(reason)) => (reason.clone(), Some(Problem::Failure)),
        None => (messages.text(MessageId::StimulusNoRecording), None),
    };
    let _ = fact_rows_on(
        ui,
        &[Fact {
            problem,
            ..Fact::new(&holds, &value)
        }],
        label_width,
    );
    let current = read_field(&stage.working, WAVE_CHANNEL).trim().to_owned();
    let channels = match &recording {
        Some(Ok(recording)) if !stage.read_only => recording.channels,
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
    if property_row_combo_labelled(
        ui,
        &label,
        "workbench.stimulus.wave.channel",
        &mut selected,
        &choices,
        channels > 0,
        label_width,
    ) && selected != current
    {
        actions.push(StageAction::CommitField {
            field: WAVE_CHANNEL.to_owned(),
            value: selected,
        });
    }
    note(ui, &messages.text(MessageId::StimulusWaveNote));
}

/// What [`wave_editor`] will take in a column `width` wide.
pub(super) fn wave_height(
    ui: &Ui,
    cx: &Cx<'_, DesignFeature>,
    sheet: &PropertySheet,
    width: f32,
) -> f32 {
    let file = sheet.get("file").into_iter().collect::<Vec<_>>();
    ROW_HEIGHT
        + grid_height(ui, &file, width)
        + 2.0 * row_pitch(ui)
        + note_height(
            ui,
            &cx.wb.messages().text(MessageId::StimulusWaveNote),
            width,
        )
}

#[cfg(test)]
mod tests {
    use super::{ImportInto, StimulusFamily, size_text, takes};

    /// A file picked for one type is not taken by a stimulus whose type was
    /// changed while the picker was open.
    #[test]
    fn a_file_picked_for_one_type_is_not_taken_by_another() {
        assert!(takes(ImportInto::Points, StimulusFamily::Pwl));
        assert!(!takes(ImportInto::Points, StimulusFamily::Sin));
        assert!(!takes(ImportInto::Points, StimulusFamily::PwlFile));
        assert!(takes(ImportInto::File, StimulusFamily::PwlFile));
        assert!(takes(ImportInto::File, StimulusFamily::WaveFile));
        assert!(!takes(ImportInto::File, StimulusFamily::Pwl));
        assert!(!takes(ImportInto::File, StimulusFamily::Sin));
    }

    #[test]
    fn a_size_is_read_in_kilobytes_and_megabytes() {
        assert_eq!(size_text(23), "23 B");
        assert_eq!(size_text(12_400), "12.4 kB");
        assert_eq!(size_text(3_260_000), "3.3 MB");
    }
}
