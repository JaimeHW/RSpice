//! The Netlist workspace's inspector: the card under the caret and the
//! file in front, the generated netlist's design, or the run a run input is
//! of. Its findings are listed in Problems, not here.

use std::ops::Range;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use egui::Ui;
use rspice_ui_kit::panels::{Problem, section_header};

use crate::product::ContentDigest;
use crate::state::{DeckId, GenerationRefusal, NetlistDocumentId, TextEncoding};
use crate::workbench::documents::deck_files::{LineEnding, OpenFile, ReadInclude};
use crate::workbench::documents::netlist_document::language::{KeptCard, NetlistProjectIndex};
use crate::workbench::documents::netlist_document::{
    NetlistDocumentState, active_deck_file_in, active_dependency_in,
};
use crate::workbench::{MessageCatalog, MessageId};
use rspice_app_state::workbench::app_state::model::Model;

use super::super::super::design_system::{
    Fact, fact_label_width, fact_row_control_on, fact_row_wrapped_on, fact_rows_on, property_row,
    property_row_height, property_row_problem,
};
use crate::ui::widgets::Button;

/// What the Netlist workspace's inspector reads: the model, the netlist
/// editor's state and the message catalogue.
#[derive(Clone, Copy)]
pub(crate) struct SourceInspector<'a> {
    pub(crate) model: &'a Model,
    pub(crate) netlist: &'a NetlistDocumentState,
    /// The deck's index, while the deck or an include of it is in front.
    pub(crate) index: Option<&'a NetlistProjectIndex>,
    /// What Netlist details shows of the card under the caret.
    pub(crate) card: Option<&'a KeptCard>,
    /// Whether the deck or an include of it is in front and its index is
    /// not built yet.
    pub(crate) reading_deck: bool,
    pub(crate) messages: MessageCatalog,
}

/// What the reader asked of Netlist details as it drew.
#[derive(Debug, Default)]
pub(in crate::workbench) struct SourceInspectorAsked {
    /// The Generated netlist's Show in schematic was pressed.
    pub(in crate::workbench) show_in_schematic: bool,
    /// The open deck the include in front is to be read in the context of,
    /// picked on its Included by row.
    pub(in crate::workbench) include_deck: Option<DeckId>,
}

/// Draw the Netlist workspace's inspector: where the text in front comes
/// from. Its findings are listed once, in Problems, and marked in the
/// editor's gutter beside their lines.
#[must_use]
pub(in crate::workbench) fn source_editing_inspector(
    ui: &mut Ui,
    reads: &SourceInspector<'_>,
) -> SourceInspectorAsked {
    use crate::workbench::documents::netlist_document::NetlistRoot;
    let mut asked = SourceInspectorAsked::default();
    // With every tab closed nothing is in front to state anything of.
    if reads.netlist.shows_nothing() {
        return asked;
    }
    if active_dependency_in(reads.model, reads.netlist).is_some() {
        dependency_provenance(ui, reads);
        return asked;
    }
    match &reads.netlist.front {
        crate::workbench::documents::netlist_document::NetlistTab::RunInput { run, point } => {
            run_input_facts(ui, reads, *run, *point);
        }
        front => match front.root_kind() {
            NetlistRoot::Deck => asked.include_deck = deck_file_provenance(ui, reads),
            NetlistRoot::Comparison => comparison_facts(ui, reads),
            _ => asked.show_in_schematic = generated_provenance(ui, reads),
        },
    }
    asked
}

/// The Generated netlist: the card under the caret, then the part or the
/// note and the sheet that wrote its line, with Show in schematic, then the
/// netlist's design, test, lines and, when it cannot be built, why.
/// Whether the reader pressed Show in schematic.
///
/// The input revision, the input digest and the netlist digest were three
/// counters and hashes a designer cannot act on; the generator's healthy
/// states reported success. Neither is stated.
fn generated_provenance(ui: &mut Ui, reads: &SourceInspector<'_>) -> bool {
    let facts = kept_generated_facts(ui, reads);
    let label_width = reads
        .card
        .map_or(0.0, |card| card_label_width(ui, card))
        .max(facts.label_width);
    if let Some(card) = reads.card {
        card_sections(ui, card, label_width, reads.messages);
    }
    let [
        written_by,
        netlist,
        show,
        design,
        test,
        lines,
        state,
        reason,
    ] = &facts.words;
    let mut pressed = false;
    if let Some(written) = &facts.written {
        section_header(ui, written_by, None);
        let rows = written
            .rows
            .iter()
            .map(|(label, value, code)| {
                if *code {
                    Fact::code(label, value)
                } else {
                    Fact::new(label, value)
                }
            })
            .collect::<Vec<_>>();
        let _ = fact_rows_on(ui, &rows, label_width);
        pressed = fact_row_control_on(ui, "", label_width, |ui| {
            Button::new(show)
                .compact()
                .unavailable(written.refusal.as_deref())
                .show(ui)
                .clicked()
        });
    }
    section_header(ui, netlist, None);
    let mut rows = Vec::with_capacity(4);
    if let Some(value) = &facts.design {
        rows.push(Fact::code(design, value));
    }
    rows.push(Fact::new(test, &facts.test));
    if let Some(count) = &facts.lines {
        rows.push(Fact::new(lines, count));
    }
    if let Some((value, problem)) = &facts.state {
        rows.push(Fact::new(state, value).problem(*problem));
    }
    let _ = fact_rows_on(ui, &rows, label_width);
    if let Some(why) = &facts.reason {
        fact_row_wrapped_on(ui, &Fact::new(reason, why), label_width);
    }
    pressed
}

/// What Netlist details states of the Generated netlist, and what it was
/// worked out from.
struct GeneratedFacts {
    /// The generated document, by id and revision.
    document: Option<(NetlistDocumentId, u64)>,
    /// The line under the caret, from 1.
    line: usize,
    /// The design's inputs as this frame observed them, and why they cannot
    /// be built.
    input: Option<ContentDigest>,
    refusal: Option<GenerationRefusal>,
    test: String,
    line_count: Option<usize>,
    messages: MessageCatalog,
    points: u32,
    /// Written by, Netlist, Show in schematic, and the Netlist section's
    /// labels: Design, Test, Lines, State, Reason.
    words: [String; 8],
    written: Option<WrittenBy>,
    design: Option<String>,
    lines: Option<String>,
    state: Option<(String, Problem)>,
    reason: Option<String>,
    label_width: f32,
}

/// What wrote a line of the Generated netlist.
struct WrittenBy {
    /// The part, or the SPICE directive note, then the sheet: each label,
    /// value, and whether the value is a name.
    rows: Vec<(String, String, bool)>,
    /// Why Show in schematic cannot go there, as the status bar says it.
    refusal: Option<String>,
}

/// What Netlist details states of the Generated netlist: worked out on the
/// frame the netlist, the line under the caret, the design's inputs, the
/// test or the language change, and kept for the frames between. Finding a
/// part reads its schematic, which takes a frame as long as the schematic is.
fn kept_generated_facts(ui: &Ui, reads: &SourceInspector<'_>) -> Arc<GeneratedFacts> {
    let model = reads.model;
    let artifacts = &model.netlist_artifacts;
    let document = artifacts
        .generated_document
        .as_ref()
        .map(|document| (document.id(), document.revision().get()));
    let line = reads.netlist.cursor_line + 1;
    let test = model.sim_setup.active_plan_name().as_str();
    let line_count = reads.index.and_then(|index| index.line_count_of(None));
    let points = ui.ctx().pixels_per_point().to_bits();
    let id = egui::Id::new("netlist-details-generated");
    if let Some(kept) = ui.data(|data| data.get_temp::<Arc<GeneratedFacts>>(id))
        && kept.document == document
        && kept.line == line
        && kept.input == artifacts.current_generation_input_digest
        && kept.refusal == artifacts.generation_refusal
        && kept.test == test
        && kept.line_count == line_count
        && kept.messages == reads.messages
        && kept.points == points
    {
        return kept;
    }
    let messages = reads.messages;
    let words = [
        MessageId::NetlistDetailsWrittenBy,
        MessageId::NetlistDetailsNetlist,
        MessageId::NetlistDetailsShowInSchematic,
        MessageId::NetlistDetailsDesign,
        MessageId::NetlistDetailsTest,
        MessageId::NetlistFirstLines,
        MessageId::NetlistState,
        MessageId::NetlistStateReason,
    ]
    .map(|word| messages.text(word));
    let written = written_by(model, reads.netlist, line, messages);
    let label_width = fact_label_width(
        ui,
        words[3..].iter().map(String::as_str).chain(
            written
                .iter()
                .flat_map(|written| written.rows.iter().map(|(label, ..)| label.as_str())),
        ),
    );
    let design = artifacts
        .generated_document
        .as_ref()
        .and_then(|document| document.generated_artifact())
        .and_then(|artifact| artifact.source_map().first())
        .map(|entry| entry.view_identity().to_owned());
    let facts = Arc::new(GeneratedFacts {
        document,
        line,
        input: artifacts.current_generation_input_digest,
        refusal: artifacts.generation_refusal.clone(),
        test: test.to_owned(),
        line_count,
        messages,
        points,
        written,
        design,
        lines: line_count.map(|count| count.to_string()),
        state: generated_state(model).map(|(label, problem)| (messages.text(label), problem)),
        reason: artifacts
            .generation_refusal
            .as_ref()
            .and_then(GenerationRefusal::refused_sentence),
        words,
        label_width,
    });
    ui.data_mut(|data| data.insert_temp(id, Arc::clone(&facts)));
    facts
}

/// What wrote line `line` of the Generated netlist: the part, as its
/// schematic names it now, or the SPICE directive note, and the sheet; and
/// why Show in schematic cannot go there, when it cannot. `None` for a line
/// neither wrote, such as an analysis card or `.end`.
fn written_by(
    model: &Model,
    netlist: &NetlistDocumentState,
    line: usize,
    messages: MessageCatalog,
) -> Option<WrittenBy> {
    use crate::workbench::documents::netlist_document::cross_probe;

    let entry = model
        .netlist_artifacts
        .generated_document
        .as_ref()?
        .generated_artifact()?
        .source_map_entry(line)?;
    let first = if let Some((_, note_line)) = entry.directive_note() {
        let note = note_line.map_or_else(
            || messages.text(MessageId::NetlistDetailsDirective),
            |at| {
                messages.format(
                    MessageId::NetlistDetailsDirectiveLine,
                    &[("line", &at.to_string())],
                )
            },
        );
        (messages.text(MessageId::NetlistDetailsNote), note, false)
    } else {
        let component = entry.component_id()?;
        // The part as its schematic names it now; a part since deleted, or
        // on a schematic not found, by the name the netlist gives it.
        let named = crate::state::CellViewRef::from_key(entry.view_identity())
            .and_then(|sheet| {
                model.workspace.schematic_of_root(
                    &sheet,
                    &model.workspace.content.active_view,
                    &model.schematic,
                )
            })
            .and_then(|drawing| {
                drawing
                    .design
                    .document()
                    .components
                    .iter()
                    .find(|part| part.id == component)
                    .map(|part| part.name.clone())
            })
            .filter(|name| !name.is_empty())
            .or_else(|| entry.instance_identity().map(str::to_owned))
            .unwrap_or_default();
        (messages.text(MessageId::NetlistDetailsPart), named, true)
    };
    let refusal = cross_probe::schematic_target(model, netlist, None)
        .err()
        .map(|reason| {
            messages.format(
                MessageId::NetlistCannotShowInSchematic,
                &[("reason", reason)],
            )
        });
    Some(WrittenBy {
        rows: vec![
            first,
            (
                messages.text(MessageId::NetlistDetailsSheet),
                entry.view_identity().to_owned(),
                true,
            ),
        ],
        refusal,
    })
}

/// A run's input: the run, the point of it when it read several, whether
/// it ran a deck or the plan, and when it finished.
fn run_input_facts(ui: &mut Ui, reads: &SourceInspector<'_>, run: u64, point: Option<usize>) {
    use crate::workbench::MessageId;
    let messages = reads.messages;
    let simulation = &reads.model.simulation;
    section_header(
        ui,
        &messages.text(MessageId::NetlistInspectorRunInput),
        None,
    );
    property_row(
        ui,
        &messages.text(MessageId::NetlistInspectorRun),
        &run.to_string(),
    );
    let points = simulation
        .retained
        .executed_decks
        .get(run)
        .map_or(&[][..], |deck| deck.points.as_slice());
    if let Some(index) = point
        && points.len() > 1
        && let Some(of) = points.get(index)
    {
        property_row(
            ui,
            &messages.text(MessageId::NetlistInspectorPoint),
            &messages.format(
                MessageId::NetlistInspectorPointOf,
                &[
                    ("point", &(index + 1).to_string()),
                    ("count", &points.len().to_string()),
                    ("label", &of.label),
                ],
            ),
        );
    }
    let Some(record) = simulation
        .retained
        .runs
        .iter()
        .find(|record| record.id == run)
    else {
        return;
    };
    if let Some(receipt) = record.prepared_receipt() {
        // A run of a plan names the plan, while the project still has it.
        let ran = if receipt.source_domain() == crate::state::AnalysisResultSourceDomain::ManualDeck
        {
            messages.text(MessageId::NetlistInspectorRanDeck)
        } else {
            receipt
                .simulation_plan_id()
                .and_then(|id| reads.model.sim_setup.plan_name(id))
                .map(|name| name.as_str().to_owned())
                .unwrap_or_else(|| messages.text(MessageId::NetlistInspectorRanPlan))
        };
        property_row(ui, &messages.text(MessageId::NetlistInspectorRan), &ran);
    }
    if record.elapsed_time > 0.0
        && let Some(finished) = local_time(record.timestamp + record.elapsed_time)
    {
        property_row(
            ui,
            &messages.text(MessageId::NetlistInspectorFinished),
            &finished,
        );
    }
}

/// An instant on the reader's clock, `2026-10-16 14:03:12`; `None` when the
/// clock did not know it.
fn local_time(unix_seconds: f64) -> Option<String> {
    if !(unix_seconds.is_finite() && unix_seconds > 0.0) {
        return None;
    }
    let local = crate::time_compat::local_date_time((unix_seconds * 1_000.0) as u64)?;
    Some(format!(
        "{:04}-{:02}-{:02} {:02}:{:02}:{:02}",
        local.year(),
        u8::from(local.month()),
        local.day(),
        local.hour(),
        local.minute(),
        local.second()
    ))
}

/// A comparison: the two texts it compares, by name, and how many lines
/// the second adds to the first and takes from it.
fn comparison_facts(ui: &mut Ui, reads: &SourceInspector<'_>) {
    use crate::workbench::MessageId;
    let Some((left, right)) = reads.netlist.comparison_sides else {
        return;
    };
    let messages = reads.messages;
    let name = |side| {
        crate::workbench::chrome::document_bar::code::compare_side_name(
            reads.model,
            reads.netlist,
            messages,
            side,
        )
    };
    section_header(
        ui,
        &messages.text(MessageId::NetlistNavigatorRevisionComparison),
        None,
    );
    property_row(
        ui,
        &messages.text(MessageId::NetlistInspectorCompareFrom),
        &name(left),
    );
    property_row(
        ui,
        &messages.text(MessageId::NetlistInspectorCompareTo),
        &name(right),
    );
    let (added, removed) = crate::workbench::documents::netlist_document::diff_line_counts(
        &reads.netlist.generated_diff_source,
    );
    let lines = |count: usize| {
        messages.format(
            if count == 1 {
                MessageId::NetlistInspectorLineCountSingular
            } else {
                MessageId::NetlistInspectorLineCount
            },
            &[("count", &count.to_string())],
        )
    };
    property_row(
        ui,
        &messages.text(MessageId::NetlistInspectorLinesAdded),
        &lines(added),
    );
    property_row(
        ui,
        &messages.text(MessageId::NetlistInspectorLinesRemoved),
        &lines(removed),
    );
}

/// The deck or one of its includes in front: the card under the caret, then
/// the file.
/// A deck's file or an include of it: the card under the caret, then the
/// file. The deck the reader picked on an include's Included by row, when
/// more than one open deck reads it.
fn deck_file_provenance(ui: &mut Ui, reads: &SourceInspector<'_>) -> Option<DeckId> {
    let messages = reads.messages;
    let Some(file) = active_deck_file_in(reads.netlist) else {
        // A deck whose file is missing: the path it was last at, and that
        // it is missing.
        if let Some(missing) = crate::workbench::documents::deck_files::missing_deck_in_front(
            reads.model,
            reads.netlist,
        ) {
            property_row(
                ui,
                &messages.text(MessageId::SourceFileFile),
                &missing.path.display().to_string(),
            );
            property_row_problem(
                ui,
                &messages.text(MessageId::NetlistState),
                &messages.text(MessageId::NetlistDeckMissingState),
                Some(Problem::Failure),
            );
        }
        return None;
    };
    // One label column for the card's sections and the file's, so every
    // value starts at the same place. Both widths are measured once and
    // kept, as is every text the File section states.
    let facts = kept_file_facts(ui, reads, file);
    let label_width = reads
        .card
        .map_or(0.0, |card| card_label_width(ui, card))
        .max(facts.label_width);
    if let Some(card) = reads.card {
        card_sections(ui, card, label_width, messages);
    }
    // The open decks that read the include in front, which its tab can
    // read it in the context of: a few decks' lists, looked through.
    let readers = match &reads.netlist.front {
        crate::workbench::documents::netlist_document::NetlistTab::Include {
            deck: Some(holder),
            path,
        } => crate::workbench::documents::deck_files::included_by(reads.netlist, *holder, path)
            .into_iter()
            .map(|(id, name)| (id, name, id == *holder))
            .collect(),
        _ => Vec::new(),
    };
    let picked = file_section(ui, &facts, &readers, label_width);
    if reads.reading_deck {
        crate::workbench::code::netlist_first::reading_line(ui, messages);
    }
    picked
}

/// The card under the caret: a section for what it is and for each name it
/// defines, read once for the card. Only the rows in view are drawn, so a
/// model a thousand devices use costs a frame what a screen of rows costs.
fn card_sections(ui: &mut Ui, card: &KeptCard, label_width: f32, messages: MessageCatalog) {
    let pitch = property_row_height(ui) + ui.spacing().item_spacing.y;
    for section in &card.sections {
        section_header(ui, &section.heading, None);
        let shown = rows_in_view(ui, section.rows.len(), pitch);
        let facts = section.rows[shown.clone()]
            .iter()
            .map(|row| {
                if row.code {
                    Fact::code(&row.label, &row.value)
                } else {
                    Fact::new(&row.label, &row.value)
                }
            })
            .collect::<Vec<_>>();
        spaced_rows(ui, &facts, shown, section.rows.len(), pitch, label_width);
        match section.used_by.as_deref() {
            None => {}
            Some([]) => {
                let _ = fact_rows_on(
                    ui,
                    &[Fact::new(card.used_by_label(), card.used_by_nothing())],
                    label_width,
                );
            }
            Some(users) => {
                let shown = rows_in_view(ui, users.len(), pitch);
                let words = users[shown.clone()]
                    .iter()
                    .map(|user| card.user_words(*user, messages))
                    .collect::<Vec<_>>();
                let facts = words
                    .iter()
                    .zip(shown.clone())
                    .map(|(words, at)| {
                        Fact::new(if at == 0 { card.used_by_label() } else { "" }, words)
                    })
                    .collect::<Vec<_>>();
                spaced_rows(ui, &facts, shown, users.len(), pitch, label_width);
            }
        }
    }
}

/// How wide the label column has to be for the labels of `card`'s
/// sections: measured once for the card and kept, as a model of a hundred
/// values has a hundred labels.
fn card_label_width(ui: &Ui, card: &KeptCard) -> f32 {
    card.label_width(ui.ctx().pixels_per_point(), || {
        fact_label_width(
            ui,
            card.sections.iter().flat_map(|section| {
                section
                    .rows
                    .iter()
                    .map(|row| row.label.as_str())
                    .chain(section.used_by.as_ref().map(|_| card.used_by_label()))
            }),
        )
    })
}

/// Which of `count` rows `pitch` apart, the first at the cursor, the
/// panel's view shows.
fn rows_in_view(ui: &Ui, count: usize, pitch: f32) -> Range<usize> {
    let top = ui.cursor().top();
    let view = ui.clip_rect();
    let first = (((view.top() - top) / pitch).floor().max(0.0) as usize).min(count);
    let end = (((view.bottom() - top) / pitch).ceil().max(0.0) as usize).clamp(first, count);
    first..end
}

/// `facts`, rows `shown` of `count` rows `pitch` apart, with the room the
/// rows before and after them take left empty.
fn spaced_rows(
    ui: &mut Ui,
    facts: &[Fact<'_>],
    shown: Range<usize>,
    count: usize,
    pitch: f32,
    label_width: f32,
) {
    ui.add_space(shown.start as f32 * pitch);
    let _ = fact_rows_on(ui, facts, label_width);
    ui.add_space((count - shown.end) as f32 * pitch);
}

/// What the File section states of the file in front, and what it was
/// worked out from.
struct FileFacts {
    path: PathBuf,
    /// The files the deck's last check read, held so that no later list
    /// can take its place in memory and pass for it.
    read: Option<Arc<[ReadInclude]>>,
    /// How many lines the deck's index counts in the file.
    line_count: Option<usize>,
    encoding: TextEncoding,
    line_ending: LineEnding,
    messages: MessageCatalog,
    points: u32,
    heading: String,
    labels: [String; 5],
    path_text: String,
    included: Option<String>,
    lines: Option<String>,
    encoding_text: String,
    line_ending_text: String,
    label_width: f32,
}

/// What the File section states of `file`: worked out on the frame the
/// file, its line count, the files the deck's check read or the language
/// change, and kept for the frames between.
fn kept_file_facts(ui: &Ui, reads: &SourceInspector<'_>, file: &OpenFile) -> Arc<FileFacts> {
    let include = reads.netlist.front.include();
    let read = reads.netlist.front_deck().map(|deck| &deck.read_includes);
    let line_count = reads.index.and_then(|index| index.line_count_of(include));
    let points = ui.ctx().pixels_per_point().to_bits();
    let id = egui::Id::new("netlist-details-file");
    if let Some(kept) = ui.data(|data| data.get_temp::<Arc<FileFacts>>(id))
        && kept.path == file.path
        && kept.line_count == line_count
        && match (&kept.read, read) {
            (Some(kept), Some(read)) => Arc::ptr_eq(kept, read),
            (None, None) => true,
            _ => false,
        }
        && kept.encoding == file.encoding
        && kept.line_ending == file.line_ending
        && kept.messages == reads.messages
        && kept.points == points
    {
        return kept;
    }
    let messages = reads.messages;
    let labels = [
        MessageId::NetlistDetailsPath,
        MessageId::NetlistDetailsIncluded,
        MessageId::NetlistFirstLines,
        MessageId::NetlistEncoding,
        MessageId::SourceLineEndings,
    ]
    .map(|label| messages.text(label));
    let label_width = fact_label_width(ui, labels.iter().map(String::as_str));
    let facts = Arc::new(FileFacts {
        path: file.path.clone(),
        read: read.cloned(),
        line_count,
        encoding: file.encoding,
        line_ending: file.line_ending,
        messages,
        points,
        heading: messages.text(MessageId::SourceFileFile),
        path_text: file.path.display().to_string(),
        included: include.and_then(|_| included_from(reads.netlist, &file.path, messages)),
        lines: line_count.map(|count| count.to_string()),
        encoding_text: file.encoding.label().to_owned(),
        line_ending_text: file.line_ending.label(messages),
        labels,
        label_width,
    });
    ui.data_mut(|data| data.insert_temp(id, Arc::clone(&facts)));
    facts
}

/// The file in front: its whole path, on the lines it needs, the line that
/// includes it, how many lines it has, and the encoding and line endings
/// Save writes it back in. An include more than one open deck reads names
/// those `readers` on a switch in place of the line, the deck it is read
/// in the context of picked: the deck the reader switches to.
fn file_section(
    ui: &mut Ui,
    facts: &FileFacts,
    readers: &[(DeckId, String, bool)],
    label_width: f32,
) -> Option<DeckId> {
    let [path, included, lines, encoding, line_endings] = &facts.labels;
    section_header(ui, &facts.heading, None);
    fact_row_wrapped_on(ui, &Fact::new(path, &facts.path_text), label_width);
    let mut picked = None;
    if readers.len() > 1 {
        let names = readers
            .iter()
            .map(|(_, name, _)| name.clone())
            .collect::<Vec<_>>();
        let current = readers
            .iter()
            .find(|(.., holds)| *holds)
            .map_or("", |(_, name, _)| name.as_str());
        let chosen = fact_row_control_on(ui, included, label_width, |ui| {
            let width = ui.available_width();
            crate::ui::widgets::compact_select_with_response(
                ui,
                "netlist-details-included-by",
                included,
                current,
                &names,
                width,
            )
            .picked
        });
        picked = chosen
            .and_then(|index| readers.get(index))
            .filter(|(.., holds)| !*holds)
            .map(|(id, ..)| *id);
    }
    let mut rows = Vec::with_capacity(4);
    if let Some(at) = facts.included.as_ref().filter(|_| readers.len() < 2) {
        rows.push(Fact::new(included, at));
    }
    if let Some(count) = &facts.lines {
        rows.push(Fact::new(lines, count));
    }
    rows.push(Fact::new(encoding, &facts.encoding_text));
    rows.push(Fact::new(line_endings, &facts.line_ending_text));
    let _ = fact_rows_on(ui, &rows, label_width);
    picked
}

/// The line of the deck that reads the file at `path`, as the deck's last
/// check found it: "main.cir, line 2", the first if several do.
fn included_from(
    netlist: &NetlistDocumentState,
    path: &Path,
    messages: MessageCatalog,
) -> Option<String> {
    let read =
        netlist.front_deck()?.read_includes.iter().find(|read| {
            crate::workbench::documents::deck_files::same_file_path(&read.path, path)
        })?;
    let (owner, line) = &read.included_at;
    let owner = owner.file_name().map_or_else(
        || owner.display().to_string(),
        |name| name.to_string_lossy().into_owned(),
    );
    Some(messages.format(
        MessageId::NetlistDetailsPlace,
        &[("file", &owner), ("line", &line.to_string())],
    ))
}

fn dependency_provenance(ui: &mut Ui, reads: &SourceInspector<'_>) {
    let Some(dependency) = active_dependency_in(reads.model, reads.netlist) else {
        return;
    };
    let messages = reads.messages;
    section_header(
        ui,
        &messages.text(crate::workbench::MessageId::NetlistIncludeProvenance),
        None,
    );
    property_row(
        ui,
        &messages.text(crate::workbench::MessageId::NetlistDisplayName),
        dependency.locator().display_name(),
    );
    // Only worth a row when the deck asked for something other than what it
    // got: that difference is the thing a designer chases. When they agree the
    // row restates the display name directly above it.
    if dependency.requested_locator() != dependency.locator().display_name() {
        property_row(
            ui,
            &messages.text(crate::workbench::MessageId::NetlistRequestedAs),
            dependency.requested_locator(),
        );
    }
    // Where the bytes come from, and the one failure worth a mark here: an
    // include the deck names that nothing resolved to.
    property_row_problem(
        ui,
        &messages.text(crate::workbench::MessageId::NetlistOrigin),
        &if dependency.resolution().content_digest().is_none() {
            messages.text(crate::workbench::MessageId::NetlistUnresolved)
        } else {
            dependency
                .locator()
                .native_origin()
                .map(str::to_owned)
                .unwrap_or_else(|| {
                    messages.text(crate::workbench::MessageId::NetlistRetainedAuthenticatedSource)
                })
        },
        (dependency.resolution().content_digest().is_none()).then_some(Problem::Failure),
    );
    let relationship = messages.text(if dependency.direct_include_index().is_some() {
        crate::workbench::MessageId::NetlistDirectInclude
    } else {
        crate::workbench::MessageId::NetlistTransitiveInclude
    });
    property_row(
        ui,
        &messages.text(crate::workbench::MessageId::NetlistRelationship),
        &relationship,
    );
    if let Some(parent) = dependency.parent() {
        property_row(
            ui,
            &messages.text(crate::workbench::MessageId::NetlistParent),
            parent.display_name(),
        );
    }
}

/// What is wrong with the Generated netlist, or nothing when it can be
/// built. A deck shown, being built or being updated says nothing here; the
/// page and its toolbar say it.
fn generated_state(model: &Model) -> Option<(MessageId, Problem)> {
    match model.netlist_artifacts.generation_refusal.as_ref()? {
        crate::state::GenerationRefusal::NothingToNetlist { .. } => {
            Some((MessageId::NetlistStateNoParts, Problem::Warning))
        }
        crate::state::GenerationRefusal::Refused { .. } => {
            Some((MessageId::NetlistStateCannotBeBuilt, Problem::Failure))
        }
    }
}

#[cfg(test)]
mod tests;
