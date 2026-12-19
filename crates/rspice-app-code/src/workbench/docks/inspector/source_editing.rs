//! The Netlist workspace's inspector: the card under the caret and the
//! file in front, the generated netlist's design, or the run a run input is
//! of. Its findings are listed in Problems, not here.

use std::ops::Range;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use egui::Ui;
use rspice_ui_kit::panels::{Problem, section_header};

use crate::state::TextEncoding;
use crate::workbench::documents::deck_files::{LineEnding, OpenFile, ReadInclude};
use crate::workbench::documents::netlist_document::language::{KeptCard, NetlistProjectIndex};
use crate::workbench::documents::netlist_document::{
    NetlistDocumentState, active_deck_file_in, active_dependency_in,
};
use crate::workbench::{MessageCatalog, MessageId};
use rspice_app_state::workbench::app_state::model::Model;

use super::super::super::design_system::{
    Fact, fact_label_width, fact_row_wrapped_on, fact_rows_on, property_row, property_row_height,
    property_row_problem,
};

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

/// Draw the Netlist workspace's inspector: where the text in front comes
/// from. Its findings are listed once, in Problems, and marked in the
/// editor's gutter beside their lines.
pub(in crate::workbench) fn source_editing_inspector(ui: &mut Ui, reads: &SourceInspector<'_>) {
    use crate::workbench::documents::netlist_document::NetlistRoot;

    if active_dependency_in(reads.model, reads.netlist).is_some() {
        dependency_provenance(ui, reads);
        return;
    }
    match &reads.netlist.front {
        crate::workbench::documents::netlist_document::NetlistTab::RunInput { run, point } => {
            run_input_facts(ui, reads, *run, *point);
        }
        front => match front.root_kind() {
            NetlistRoot::Deck => deck_file_provenance(ui, reads),
            NetlistRoot::Comparison => comparison_facts(ui, reads),
            _ => generated_provenance(ui, reads.model, reads.messages),
        },
    }
}

/// Where the generated deck came from, and what is wrong with it.
///
/// The input revision, the input digest and the netlist digest were three
/// counters and hashes a designer cannot act on; the generator's healthy
/// states reported success. What is left is the cellview that produced the
/// deck, and a marked line, with the reason, when the design has nothing to
/// netlist or the netlist cannot be built.
fn generated_provenance(ui: &mut Ui, model: &Model, messages: MessageCatalog) {
    let source = model
        .netlist_artifacts
        .generated_document
        .as_ref()
        .and_then(|document| document.generated_artifact())
        .and_then(|artifact| artifact.source_map().first())
        .map(|entry| entry.view_identity().to_owned());
    if let Some(source) = source {
        property_row(ui, &messages.text(MessageId::NetlistGeneratedFrom), &source);
    }
    if let Some((label, problem)) = generated_state(model) {
        property_row_problem(
            ui,
            &messages.text(MessageId::NetlistState),
            &messages.text(label),
            Some(problem),
        );
    }
    if let Some(reason) = model
        .netlist_artifacts
        .generation_refusal
        .as_ref()
        .and_then(crate::state::GenerationRefusal::refused_sentence)
    {
        property_row(ui, &messages.text(MessageId::NetlistStateReason), &reason);
    }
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
fn deck_file_provenance(ui: &mut Ui, reads: &SourceInspector<'_>) {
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
        return;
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
    file_section(ui, &facts, label_width);
    if reads.reading_deck {
        crate::workbench::code::netlist_first::reading_line(ui, messages);
    }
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
    let read = reads
        .netlist
        .open_deck
        .as_ref()
        .map(|deck| &deck.read_includes);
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
/// Save writes it back in.
fn file_section(ui: &mut Ui, facts: &FileFacts, label_width: f32) {
    let [path, included, lines, encoding, line_endings] = &facts.labels;
    section_header(ui, &facts.heading, None);
    fact_row_wrapped_on(ui, &Fact::new(path, &facts.path_text), label_width);
    let mut rows = Vec::with_capacity(4);
    if let Some(at) = &facts.included {
        rows.push(Fact::new(included, at));
    }
    if let Some(count) = &facts.lines {
        rows.push(Fact::code(lines, count));
    }
    rows.push(Fact::new(encoding, &facts.encoding_text));
    rows.push(Fact::new(line_endings, &facts.line_ending_text));
    let _ = fact_rows_on(ui, &rows, label_width);
}

/// The line of the deck that reads the file at `path`, as the deck's last
/// check found it: "main.cir, line 2", the first if several do.
fn included_from(
    netlist: &NetlistDocumentState,
    path: &Path,
    messages: MessageCatalog,
) -> Option<String> {
    let read = netlist
        .open_deck
        .as_ref()?
        .read_includes
        .iter()
        .find(|read| crate::workbench::documents::deck_files::same_file_path(&read.path, path))?;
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
