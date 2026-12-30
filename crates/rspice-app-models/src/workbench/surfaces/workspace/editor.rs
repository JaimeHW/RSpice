//! The one model being edited, on the page in place of the parts: its text,
//! its parameters and its datasheet points on tabs of the left column, the
//! first two kept in step both ways, and its curves on the right, drawn from
//! the text as it stands whichever tab is open. A pane is drawn only for what there is: a subcircuit that takes no
//! parameters is its text alone.

use std::path::PathBuf;
use std::sync::Arc;

use egui::text::{LayoutJob, TextFormat};
use egui::{FontId, Rect, Ui, UiBuilder, pos2, vec2};
use rspice_core::engine::ModelBinAxisRange;
use rspice_core::library::WrittenDefinition;
use rspice_model_library::{DatasheetCurve, bin_range_text};
use rspice_vocabulary::property::{deck_number_spelling, shown_number_spelling};

use crate::state::TextSnapshot;
use crate::state::model_library::{LibraryPartKind, ModelLibraryManager};
use crate::ui::palette::Palette;
use crate::ui::theme::{self, FontWeight};
use crate::ui::tokens::{self, Tokens};
use crate::ui::widgets::table::{CellEditor, EditOutcome, TableState};
use crate::ui::widgets::{
    ActionPlace, Button, DockStrip, PageBar, Problem, StripTab, bar_actions, bar_button,
    compact_page_bar_height, compact_select_mono_width, compact_select_mono_with_details,
};
use crate::workbench::app_state::{
    SizeBinEdit, UnsavedModelEdit, escape_owner_was_let_go, report_escape_owner,
};
use crate::workbench::framework::feature::Cx;
use crate::workbench::framework::requests::StandardCommand;
use crate::workbench::models::ModelsFeature;
use rspice_app_workbench::workbench::text_editor::editor_font;
use rspice_app_workbench::workbench::text_editor::text_editor_commands::EditorSyntax;
use rspice_app_workbench::workbench::text_editor::virtual_text_editor::{
    SourceMark, VirtualEditorStyle, show_virtual_text_editor,
};

use super::super::model_curves::{EditedText, RunReads, TextPart};
use super::card::{self, ParameterRow};
use super::catalog::{Catalog, DraftPart, Kept, PartForm, PartRow, size_bins};
use super::datasheet::{self, DatasheetView, Sheet};
use super::{EditSave, ModelsWorkspace, Switch};

/// The key a model written from nothing is held under: the catalog has no
/// row for it until it is saved.
const NEW_KEY: &str = "new\u{1f}";

/// What the key of a copy starts with until it is saved, before the key of
/// the part it was copied from: a model file has a name, so no part of one
/// has a key like it.
const COPY_KEY: &str = "\u{1f}copy\u{1f}";

/// The key a copy of the part `key` is held under until it is saved.
fn copy_key(key: &str) -> String {
    format!("{COPY_KEY}{}", copied_from(key))
}

/// The key of the part a copy held under `key` was made of; of any other
/// model, its own.
pub(super) fn copied_from(key: &str) -> &str {
    key.strip_prefix(COPY_KEY).unwrap_or(key)
}

/// The model being edited.
#[derive(Debug, Clone)]
pub struct ModelEdit {
    /// The catalog key of the part it was opened from, or its own for a
    /// model written from nothing.
    pub key: String,
    pub name: String,
    /// The card its text is, which its curves are drawn from: its own name,
    /// or the open size bin's.
    pub card: String,
    /// The size bins of a transistor written as several cards, by their
    /// numbers; none for a model written as one card. The open one stands in
    /// the edit itself, and here as it was when it was opened.
    pub bins: Vec<SizeBinEdit>,
    /// Which size bin is open.
    pub bin: usize,
    /// The sizes each bin is for, as the bar's list of them says; none until
    /// the list is drawn, and again once a bin's text may have changed.
    bin_sizes: Option<Vec<String>>,
    /// The library the part was read from.
    pub library: Option<String>,
    /// The file the model is written in, as the Text band names it; empty
    /// for a model written here until it is given a file.
    pub source_name: String,
    pub path: Option<PathBuf>,
    pub site: Option<rspice_model_library::ModelEditSite>,
    pub subcircuit: bool,
    /// A part RSpice may not write where it is kept, one RSpice ships or
    /// one of a library folder: its text is shown, and editing it starts a
    /// copy in the project.
    pub read_only: bool,
    /// Written here and never saved.
    pub new: bool,
    pub text: TextSnapshot,
    /// The text as last saved.
    pub saved: String,
    /// The points read off the part's datasheet, drawn over its curves.
    pub points: Arc<[DatasheetCurve]>,
    /// The points as last saved.
    pub saved_points: Arc<[DatasheetCurve]>,
    /// The points as the Datasheet tab holds them, with the cells that are
    /// no points yet; none until the reader changes one.
    pub(super) sheet: Option<Arc<Sheet>>,
    pub(super) datasheet: DatasheetView,
    pub undo: Vec<Step>,
    pub redo: Vec<Step>,
    /// The value being typed into the parameter table.
    pub(super) editing: Option<OpenValue>,
    pub table: TableState,
    /// The tab the left column has open.
    tab: EditTab,
    /// How wide the Parameters table stands whole, and the revision of the
    /// text it was measured from.
    parameters_wanted: Option<(u64, f32)>,
}

/// A parameter's value open for entry. The parameter is held by its name: a
/// value written on the card moves its row up among the ones that are set.
#[derive(Debug, Clone)]
pub(super) struct OpenValue {
    parameter: String,
    /// The value as the card wrote it when it was opened, empty where the
    /// card leaves it out.
    written: String,
    typed: String,
    focus: bool,
}

/// The model as it stood at one step of its editing.
#[derive(Debug, Clone)]
pub struct Step {
    /// The size bin the text is.
    bin: usize,
    text: String,
    /// The text of every size bin, where the step sets more than the open
    /// one's.
    bins: Option<Vec<String>>,
    points: Arc<[DatasheetCurve]>,
    sheet: Option<Arc<Sheet>>,
}

/// A tab of the editor's left column.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
enum EditTab {
    #[default]
    Text,
    Parameters,
    Datasheet,
}

impl ModelEdit {
    /// The text or the points have changes not saved, or the model was
    /// never saved. The points of a part the project does not own are still
    /// the project's to keep. What was typed for a point and is none yet is
    /// in no save, so it is never let go unasked.
    pub fn unsaved(&self) -> bool {
        self.has_changes() || !self.unread_points().is_empty()
    }

    /// Whether a save would write anything.
    pub(super) fn has_changes(&self) -> bool {
        self.points != self.saved_points
            || !self.read_only
                && (self.new
                    || !self.text.equals_str(&self.saved)
                    || self
                        .closed_bins()
                        .any(|(_, closed)| closed.text != closed.saved))
    }

    /// The size bins that are not open, with their places among the bins.
    fn closed_bins(&self) -> impl Iterator<Item = (usize, &SizeBinEdit)> {
        let bins = self.bins.iter().enumerate();
        bins.filter(|(at, _)| *at != self.bin)
    }

    /// The card that is open, as it stands.
    fn open_card(&self) -> SizeBinEdit {
        SizeBinEdit {
            card: self.card.clone(),
            site: self.site.clone(),
            text: self.text.to_string(),
            saved: self.saved.clone(),
        }
    }

    /// Every card of the model as it stands: the one it is written as, or
    /// each of its size bins.
    pub(super) fn cards(&self) -> Vec<SizeBinEdit> {
        if self.bins.is_empty() {
            return vec![self.open_card()];
        }
        let mut cards = self.bins.clone();
        cards[self.bin] = self.open_card();
        cards
    }

    /// Take `cards`, every card of the model, as a save leaves them.
    pub(super) fn set_cards(&mut self, mut cards: Vec<SizeBinEdit>) {
        let Some(open) = cards.get(self.bin).cloned() else {
            return;
        };
        if self.bins.is_empty() {
            cards.clear();
        }
        self.bins = cards;
        self.bin_sizes = None;
        self.take(open);
    }

    /// The size bins the bar lists, by name, each with the sizes it is for;
    /// `read` is the open one's text.
    fn bins_listed(&mut self, read: &WrittenDefinition) -> (Vec<String>, Vec<String>) {
        let bins = &self.bins;
        let sizes = self.bin_sizes.get_or_insert_with(|| {
            let texts = bins.iter().map(|bin| bin.text.as_str());
            texts
                .map(|text| sizes_of(&card::written_definition(text, false)))
                .collect()
        });
        let mut sizes = sizes.clone();
        let mut names = bins.iter().map(|bin| bin.card.clone()).collect::<Vec<_>>();
        if let (Some(size), Some(name)) = (sizes.get_mut(self.bin), names.get_mut(self.bin)) {
            *size = sizes_of(read);
            name.clone_from(&self.card);
        }
        (names, sizes)
    }

    fn take(&mut self, open: SizeBinEdit) {
        self.card = open.card;
        self.site = open.site;
        self.saved = open.saved;
        if !self.text.equals_str(&open.text) {
            self.text = TextSnapshot::from(open.text);
        }
    }

    /// Open the size bin at `bin`; the one open until now keeps its changes.
    fn open_bin(&mut self, bin: usize) {
        if bin == self.bin {
            return;
        }
        let Some(next) = self.bins.get(bin).cloned() else {
            return;
        };
        self.bins[self.bin] = self.open_card();
        self.bin = bin;
        self.bin_sizes = None;
        self.editing = None;
        self.take(next);
    }

    /// Whether a model never saved holds anything of the reader's own: a
    /// change to the text it was opened with, or a datasheet point.
    fn has_work(&self) -> bool {
        let changed = if self.is_from_scratch() {
            let text = self.text.to_string();
            let read = card::written_definition(&text, false);
            read.spice_type
                .is_none_or(|kind| text != blank_card(&self.name, &kind))
        } else {
            self.cards().iter().any(|card| card.text != card.saved)
        };
        changed || self.points != self.saved_points || !self.unread_points().is_empty()
    }

    /// Written here from nothing: the parts list has no row for it.
    pub fn is_from_scratch(&self) -> bool {
        self.key.starts_with(NEW_KEY)
    }

    /// Whether it is a copy of `part` that was never saved.
    fn is_copy_of(&self, part: &PartRow) -> bool {
        self.new && self.key == copy_key(&part.key)
    }

    /// The model as the parts list shows it before it is saved: as its text
    /// writes it, or, where the text writes none, as it was opened.
    pub(super) fn as_draft(&self, manager: &ModelLibraryManager) -> Option<DraftPart> {
        let cards = self.cards();
        let read = |text: fn(&SizeBinEdit) -> &str| {
            let text = cards.iter().map(text).collect::<Vec<_>>().join("\n");
            DraftPart::read(&self.key, &text, &self.points, |name| {
                super::save::library_name_for(manager, name)
            })
        };
        read(|card| &card.text).or_else(|| read(|card| &card.saved))
    }

    /// What of the Datasheet tab a save leaves out, each with why.
    pub(super) fn unread_points(&self) -> &[String] {
        self.sheet.as_ref().map_or(&[], |sheet| sheet.unread())
    }

    fn step(&self) -> Step {
        Step {
            bin: self.bin,
            text: self.text.to_string(),
            bins: None,
            points: Arc::clone(&self.points),
            sheet: self.sheet.clone(),
        }
    }

    /// The model as it stands, for a step that sets every size bin.
    fn whole_step(&self) -> Step {
        Step {
            bins: Some(self.cards().into_iter().map(|card| card.text).collect()),
            ..self.step()
        }
    }

    /// The step that takes back a return to `step`, whose size bin it opens.
    fn step_against(&mut self, step: &Step) -> Step {
        self.open_bin(step.bin);
        if step.bins.is_some() {
            self.whole_step()
        } else {
            self.step()
        }
    }

    fn return_to(&mut self, step: Step) {
        if step.bins.is_some() {
            self.bin_sizes = None;
        }
        for (bin, text) in self.bins.iter_mut().zip(step.bins.into_iter().flatten()) {
            bin.text = text;
        }
        // A part that keeps its text keeps its place in it too.
        if !self.text.equals_str(&step.text) {
            self.text = TextSnapshot::from(step.text);
        }
        self.points = step.points;
        self.sheet = step.sheet;
    }

    /// Set the model as `step` has it, which Undo takes back.
    fn replace(&mut self, step: Step) {
        self.undo.push(self.step());
        self.redo.clear();
        self.return_to(step);
    }

    /// Take back the last change, or with none do nothing.
    pub(super) fn undo(&mut self) {
        if let Some(step) = self.undo.pop() {
            let back = self.step_against(&step);
            self.redo.push(back);
            self.return_to(step);
        }
    }

    /// Make the change last taken back again, or with none do nothing.
    pub(super) fn redo(&mut self) {
        if let Some(step) = self.redo.pop() {
            let back = self.step_against(&step);
            self.undo.push(back);
            self.return_to(step);
        }
    }

    pub(super) fn replace_text(&mut self, text: String) {
        self.replace(Step {
            text,
            ..self.step()
        });
    }

    /// Set the model back to its saved text and points, every size bin of
    /// it, which Undo takes back in one step.
    fn discard(&mut self) {
        self.undo.push(self.whole_step());
        self.redo.clear();
        let saved = self.cards().into_iter().map(|card| card.saved);
        self.return_to(Step {
            bin: self.bin,
            text: self.saved.clone(),
            bins: Some(saved.collect()),
            points: Arc::clone(&self.saved_points),
            sheet: None,
        });
    }

    /// Set the model's datasheet points to those of `sheet`, which Undo
    /// takes back.
    pub(super) fn set_sheet(&mut self, sheet: Sheet) {
        self.replace(Step {
            points: Arc::clone(sheet.points()),
            sheet: Some(Arc::new(sheet)),
            ..self.step()
        });
    }

    /// Take the points the project keeps of the part now, as a step of the
    /// project's history taken back or put back leaves them: changes of the
    /// reader's own stay.
    fn follow(&mut self, catalog: &Catalog) {
        if self.new {
            return;
        }
        let Some(part) = catalog.part(&self.key) else {
            return;
        };
        if part.datasheet != self.saved_points {
            if self.points == self.saved_points {
                self.points = Arc::clone(&part.datasheet);
                self.sheet = None;
            }
            self.saved_points = Arc::clone(&part.datasheet);
        }
    }

    /// How wide the page shown beside the curves stands with nothing in it
    /// cut: the Parameters table with every column whole, or the Datasheet
    /// tab's bar and table. The text scrolls, so it asks for nothing. Each
    /// is measured again only when what it lists changes.
    fn needs(
        &mut self,
        ui: &Ui,
        rows: &[ParameterRow],
        subcircuit: bool,
        card: &datasheet::FitCard<'_>,
    ) -> f32 {
        match self.tab {
            EditTab::Text => 0.0,
            EditTab::Parameters => {
                let revision = self.text.revision();
                match self.parameters_wanted {
                    Some((measured, width)) if measured == revision => width,
                    _ => {
                        let width = if rows.is_empty() {
                            0.0
                        } else {
                            super::detail::parameter_table_width(ui, rows, subcircuit)
                        };
                        self.parameters_wanted = Some((revision, width));
                        width
                    }
                }
            }
            EditTab::Datasheet => {
                let mut view = std::mem::take(&mut self.datasheet);
                let width = if view.has_bench() {
                    view.width_wanted(ui, self, card)
                } else {
                    0.0
                };
                self.datasheet = view;
                width
            }
        }
    }

    /// Why the model can keep no datasheet points; none where it can.
    pub(super) fn points_refusal(&self) -> Option<&'static str> {
        (self.read_only && self.library.is_none()).then_some(
            "The models built into RSpice keep no points. Edit a copy in this project, and give \
             the points to the copy.",
        )
    }

    /// Make the model a copy in the project, not yet given a file.
    fn copy_into_project(&mut self) {
        self.key = copy_key(&self.key);
        self.read_only = false;
        self.new = true;
        self.source_name.clear();
        self.path = None;
    }

    /// The file the Text band names: the one the model is written in; for
    /// a model built into RSpice, that it is; nothing for a model written
    /// here and not yet given a file.
    fn file_shown(&self) -> Option<&str> {
        if self.new {
            None
        } else if self.path.is_some() {
            Some(&self.source_name)
        } else if self.read_only {
            Some("Built into RSpice")
        } else {
            None
        }
    }

    /// The edit as the project's autosave keeps it.
    fn unsaved_record(&self) -> UnsavedModelEdit {
        UnsavedModelEdit {
            key: self.key.clone(),
            name: self.name.clone(),
            card: self.card.clone(),
            bins: self.bins.clone(),
            bin: self.bin,
            library: self.library.clone(),
            site: self.site.clone(),
            subcircuit: self.subcircuit,
            new: self.new,
            text: self.text.to_string(),
            saved: self.saved.clone(),
            points: self.points.to_vec(),
            saved_points: self.saved_points.to_vec(),
        }
    }

    /// Whether `kept` holds the edit as it stands.
    fn is_kept_in(&self, kept: &UnsavedModelEdit) -> bool {
        kept.key == self.key
            && kept.site == self.site
            && kept.name == self.name
            && kept.card == self.card
            && kept.bin == self.bin
            && kept.bins == self.bins
            && kept.library == self.library
            && kept.subcircuit == self.subcircuit
            && kept.new == self.new
            && kept.saved == self.saved
            && kept.points == *self.points
            && kept.saved_points == *self.saved_points
            && self.text.equals_str(&kept.text)
    }
}

/// Keep `editing` in `kept` while it has changes not saved, and nothing
/// once it has none. Compared before it is copied: the text is copied only
/// when it changed.
pub(super) fn keep_unsaved(editing: Option<&ModelEdit>, kept: &mut Option<UnsavedModelEdit>) {
    let unsaved = editing.filter(|edit| edit.unsaved());
    match (unsaved, kept.as_ref()) {
        (None, None) => {}
        (Some(edit), Some(held)) if edit.is_kept_in(held) => {}
        (unsaved, _) => *kept = unsaved.map(ModelEdit::unsaved_record),
    }
}

/// Open `recovered`, a model edit a recovered autosave brought back, as it
/// was left and still not saved: over the part it edits while the project
/// has it, else as a model new to the project.
pub(super) fn recover(
    workspace: &mut ModelsWorkspace,
    catalog: &Catalog,
    recovered: UnsavedModelEdit,
) {
    let part = catalog.part(&recovered.key).filter(|_| !recovered.new);
    let new = part.is_none();
    workspace.editing = Some(ModelEdit {
        key: if new && !recovered.key.starts_with(NEW_KEY) {
            copy_key(&recovered.key)
        } else {
            recovered.key
        },
        name: recovered.name,
        card: recovered.card,
        bins: recovered.bins,
        bin: recovered.bin,
        bin_sizes: None,
        library: recovered.library,
        source_name: part
            .map(|part| part.source_name.clone())
            .unwrap_or_default(),
        path: recovered
            .site
            .as_ref()
            .filter(|_| !recovered.new)
            .map(|s| s.member.path.clone())
            .or_else(|| part.and_then(|p| p.path.clone())),
        site: recovered.site,
        subcircuit: recovered.subcircuit,
        read_only: part.is_some_and(|part| !writable(catalog, part)),
        new,
        saved: recovered.saved,
        text: TextSnapshot::from(recovered.text),
        points: recovered.points.into(),
        saved_points: recovered.saved_points.into(),
        sheet: None,
        datasheet: DatasheetView::default(),
        undo: Vec::new(),
        redo: Vec::new(),
        editing: None,
        table: TableState::default(),
        tab: EditTab::Text,
        parameters_wanted: None,
    });
    workspace.switching = None;
    workspace.editor_shown = true;
}

/// Whether `part` is one of the project's own models.
fn owned(catalog: &Catalog, part: &PartRow) -> bool {
    catalog
        .source(&part.source)
        .is_some_and(|source| source.kept == Kept::Project)
}

/// Whether RSpice may write `part` where it is kept: in the project's own
/// models, in the copy the project keeps of a model file, or in a model
/// file the project links on this computer. A part RSpice ships, or one of
/// a library folder, is read-only.
pub(super) fn writable(catalog: &Catalog, part: &PartRow) -> bool {
    catalog
        .source(&part.source)
        .is_some_and(|source| match source.kept {
            Kept::Project | Kept::Copied => true,
            Kept::Linked => cfg!(not(target_arch = "wasm32")),
            Kept::Library | Kept::Folder => false,
        })
}

fn edit_of(
    catalog: &Catalog,
    manager: &ModelLibraryManager,
    part: &PartRow,
    copy: bool,
) -> ModelEdit {
    let bins = part.file(manager).map(|library| size_bins(library, part));
    let bins = bins.into_iter().flatten().map(|bin| SizeBinEdit {
        card: bin.card,
        site: bin.site,
        text: bin.text.clone(),
        saved: bin.text,
    });
    let bins = bins.collect::<Vec<_>>();
    let bin = bins
        .iter()
        .position(|bin| bin.card == part.card)
        .unwrap_or(0);
    let text = part.text.clone().unwrap_or_default();
    let owned = owned(catalog, part);
    let copied = copy && !owned;
    ModelEdit {
        key: if copied {
            copy_key(&part.key)
        } else {
            part.key.clone()
        },
        name: part.name.clone(),
        card: part.card.clone(),
        bins,
        bin,
        bin_sizes: None,
        library: part.library.clone(),
        source_name: if copied {
            String::new()
        } else {
            part.source_name.clone()
        },
        site: part.site.clone(),
        path: if copied { None } else { part.path.clone() },
        subcircuit: part.form == PartForm::Subcircuit,
        read_only: !copied && !writable(catalog, part),
        new: copied,
        saved: text.clone(),
        text: TextSnapshot::from(text),
        points: Arc::clone(&part.datasheet),
        saved_points: Arc::clone(&part.datasheet),
        sheet: None,
        datasheet: DatasheetView::default(),
        undo: Vec::new(),
        redo: Vec::new(),
        editing: None,
        table: TableState::default(),
        tab: EditTab::Text,
        parameters_wanted: None,
    }
}

/// The card a new model `name` of `spice_type` starts as.
fn blank_card(name: &str, spice_type: &str) -> String {
    format!(".model {name} {spice_type}()")
}

/// A new model `name` of `spice_type`, every parameter at the engine's
/// default.
fn new_card(name: &str, spice_type: &str) -> ModelEdit {
    ModelEdit {
        key: format!("{NEW_KEY}{name}"),
        name: name.to_owned(),
        card: name.to_owned(),
        bins: Vec::new(),
        bin: 0,
        bin_sizes: None,
        library: None,
        source_name: String::new(),
        path: None,
        site: None,
        subcircuit: false,
        read_only: false,
        new: true,
        saved: String::new(),
        text: TextSnapshot::from(blank_card(name, spice_type)),
        points: Arc::default(),
        saved_points: Arc::default(),
        sheet: None,
        datasheet: DatasheetView::default(),
        undo: Vec::new(),
        redo: Vec::new(),
        editing: None,
        table: TableState::default(),
        tab: EditTab::Text,
        parameters_wanted: None,
    }
}

/// Edit `part`: as a copy in this project when `copy`. Its own changes are
/// picked up where they were left, and so is a copy of it that is not saved
/// yet; another model's changes not saved are asked about first.
pub fn open_part(
    workspace: &mut ModelsWorkspace,
    catalog: &Catalog,
    manager: &ModelLibraryManager,
    part: &PartRow,
    copy: bool,
) {
    if let Some(held) = workspace.editing.as_mut()
        && (copy && held.is_copy_of(part)
            || held.key == part.key
                && (held.new
                    || owned(catalog, part)
                    || held.site == part.site
                    || held.bins.iter().any(|bin| bin.site == part.site)))
    {
        if copy && !held.new && !owned(catalog, part) {
            if workspace.saving.is_some() {
                // A copy is made of the model as it is saved.
                workspace.switching = Some(Switch::Part {
                    key: part.key.clone(),
                    copy,
                });
                return;
            }
            held.copy_into_project();
        }
        workspace.editor_shown = true;
        return;
    }
    if workspace.editing.as_ref().is_some_and(ModelEdit::unsaved) {
        workspace.switching = Some(Switch::Part {
            key: part.key.clone(),
            copy,
        });
        return;
    }
    workspace.editing = Some(edit_of(catalog, manager, part, copy));
    workspace.editor_shown = true;
}

/// The project's own model a run reads in place of a copy of `part` saved
/// under the part's name; none while the project has none, or for a model
/// that is the project's own.
pub(super) fn own_part<'a>(
    catalog: &'a Catalog,
    manager: &ModelLibraryManager,
    part: &PartRow,
) -> Option<&'a PartRow> {
    if owned(catalog, part) {
        return None;
    }
    let subcircuit = part.form == PartForm::Subcircuit;
    let library = super::save::own_model(manager, &part.name, subcircuit)?;
    catalog.part_named(&library.name, &part.name)
}

/// Edit a copy of `part` in this project: asked about first while the
/// project has a model of its own by that name.
pub(super) fn copy_part(
    workspace: &mut ModelsWorkspace,
    catalog: &Catalog,
    manager: &ModelLibraryManager,
    part: &PartRow,
) {
    if own_part(catalog, manager, part).is_some() {
        workspace.copying = Some(part.key.clone());
    } else {
        open_part(workspace, catalog, manager, part, true);
    }
}

/// Edit a new model `name` of `spice_type`, every parameter at the engine's
/// default; another model's changes not saved are asked about first.
pub fn open_new_card(workspace: &mut ModelsWorkspace, name: &str, spice_type: &str) {
    if workspace.editing.as_ref().is_some_and(ModelEdit::unsaved) {
        workspace.switching = Some(Switch::New {
            name: name.to_owned(),
            spice_type: spice_type.to_owned(),
        });
        return;
    }
    workspace.editing = Some(new_card(name, spice_type));
    workspace.editor_shown = true;
}

/// Go on to `switch` once the model being edited is saved or let go.
pub(super) fn go_on(
    workspace: &mut ModelsWorkspace,
    catalog: &Catalog,
    manager: &ModelLibraryManager,
    switch: Switch,
) {
    match switch {
        Switch::Part { key, copy } => match catalog.part(&key) {
            Some(part) => {
                workspace.editing = Some(edit_of(catalog, manager, part, copy));
                workspace.editor_shown = true;
            }
            None => workspace.editor_shown = false,
        },
        Switch::New { name, spice_type } => {
            workspace.editing = Some(new_card(&name, &spice_type));
            workspace.editor_shown = true;
        }
        Switch::Parts => workspace.editor_shown = false,
    }
}

/// Ask for a new model's name and type.
pub(crate) fn ask_new(workspace: &mut ModelsWorkspace) {
    workspace.creating = Some(super::files::NewModel::default());
}

/// Why an action waits while the model's file is written.
const BEING_SAVED: &str = "The model is being saved.";

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum EditorAction {
    Undo,
    Redo,
    Discard,
    Save,
    Copy,
}

pub(super) fn show(ui: &mut Ui, cx: &mut Cx<'_, ModelsFeature>, catalog: &Catalog) {
    let t = Tokens::get(ui.ctx());
    ui.spacing_mut().item_spacing = vec2(0.0, 0.0);
    let Some(edit) = cx.state.workspace.editing.as_mut() else {
        return;
    };
    edit.follow(catalog);
    let text = edit.text.to_string();
    let read = card::written_definition(&text, edit.subcircuit);
    let rows = card::parameter_rows(&read, edit.subcircuit);
    let kind_line = card_kind_line(edit, &read);
    let (said, problem) = report(edit, &read);
    let (undo, redo, unsaved) = (!edit.undo.is_empty(), !edit.redo.is_empty(), edit.unsaved());
    // A part of a model file can be copied into the project rather than
    // written where it is; a model the project owns is its own already.
    let copyable = edit.read_only
        || !edit.new
            && !edit
                .library
                .as_deref()
                .and_then(|name| cx.model.model_library_manager.get_library(name))
                .is_some_and(|library| library.source_authority.is_project_owned());
    let actions: &[EditorAction] = if edit.read_only && !(undo || redo || unsaved) {
        &[EditorAction::Copy]
    } else {
        // A part RSpice ships comes here once its points have changed: a
        // copy of it is still the way to change its text.
        &[
            EditorAction::Undo,
            EditorAction::Redo,
            EditorAction::Discard,
            EditorAction::Save,
            EditorAction::Copy,
        ][..if copyable { 5 } else { 4 }]
    };
    let name = edit.name.clone();
    let (bins, sizes) = edit.bins_listed(&read);
    let bin = edit.bin;
    let mut bin_asked = None;
    let subcircuit = edit.subcircuit;
    let mut asked = None;
    let mut back = false;
    let to_design = cx.state.workspace.back_to_design;
    let saving = cx.state.workspace.is_saving();
    PageBar::new()
        .height(super::top_bar_height(ui))
        .report(said, problem)
        .show(ui, |ui| {
            back = if to_design {
                Button::new("Back")
                    .show(ui)
                    .on_hover_text("Back to the design")
                    .clicked()
            } else {
                Button::new("Parts").show(ui).clicked()
            };
            if bins.is_empty() {
                crumb(ui, Some(&name), &kind_line);
            } else {
                crumb(ui, None, "");
                bin_asked = bin_choice(ui, &bins, &sizes, bin);
                crumb(ui, Some(""), &kind_line);
            }
            bar_actions(
                ui,
                "workbench.models.editor.bar",
                actions,
                |ui, action, place: ActionPlace| {
                    let (label, refusal) = match action {
                        EditorAction::Discard if saving => ("Discard", Some(BEING_SAVED)),
                        EditorAction::Save if saving => ("Saving\u{2026}", Some(BEING_SAVED)),
                        EditorAction::Copy if saving => {
                            ("Edit a copy in this project", Some(BEING_SAVED))
                        }
                        EditorAction::Undo => ("Undo", (!undo).then_some("Nothing to undo.")),
                        EditorAction::Redo => ("Redo", (!redo).then_some("Nothing to redo.")),
                        EditorAction::Discard => {
                            ("Discard", (!unsaved).then_some("No changes to discard."))
                        }
                        EditorAction::Save => ("Save", (!unsaved).then_some("No changes to save.")),
                        EditorAction::Copy => ("Edit a copy in this project", None),
                    };
                    if bar_button(ui, place, label, refusal).clicked() {
                        asked = Some(action);
                    }
                },
            );
        });
    // Escape turns back to the parts, or to the design the model was opened
    // from, once nothing else on the page holds the keyboard: a first Escape
    // in the text leaves the text.
    let workspace = &cx.state.workspace;
    let asking = |edit: &ModelEdit| edit.datasheet.is_asking();
    if workspace.switching.is_none()
        && workspace.creating.is_none()
        && workspace.copying.is_none()
        && workspace.removing.is_none()
        && !workspace.editing.as_ref().is_some_and(asking)
        && !egui::Popup::is_any_open(ui.ctx())
        && !escape_owner_was_let_go(ui.ctx())
        && ui.ctx().memory(|memory| memory.focused().is_none())
        && ui.input(|input| input.key_pressed(egui::Key::Escape))
    {
        back = true;
    }
    let Some(edit) = cx.state.workspace.editing.as_ref() else {
        return;
    };
    let library = edit
        .library
        .as_deref()
        .and_then(|name| cx.model.model_library_manager.get_library(name));
    let kind = if subcircuit {
        LibraryPartKind::Subcircuit
    } else {
        LibraryPartKind::Model
    };
    let card_name = edit.card.clone();
    // A copy is drawn where the part it copies stands, until it is saved.
    let site = edit.site.clone();
    let saved = edit.saved.clone();
    let drawn = EditedText {
        library,
        part_id: &card_name,
        kind,
        site: site.as_ref(),
        saved: &saved,
        text: &text,
    };
    // A part no bench draws, such as a subcircuit whose pins name no
    // op-amp, gives its text and parameters the whole page.
    let part = TextPart {
        edited: drawn,
        fitting: false,
        datasheet: &edit.points,
    };
    let problem = !read.problems.is_empty();
    let reads = RunReads::of(cx.model);
    let shown = &mut cx.state.model_curves;
    let bench = part.bench(ui.ctx(), &reads, shown);
    let curves = problem || bench.is_some() || part.is_lost(ui.ctx(), &reads, shown);
    let Some(edit) = cx.state.workspace.editing.as_mut() else {
        return;
    };
    edit.datasheet.turn_to(bench, problem);
    let fit_card = datasheet::FitCard {
        rows: &rows,
        spice_type: read.spice_type.as_deref(),
        level: read.level,
        subcircuit,
        refusal: if edit.read_only {
            Some(
                "Fit changes only a model kept in this project, so make a copy here with Edit a \
                 copy in this project.",
            )
        } else if problem {
            Some("Fit cannot run while the text has a problem.")
        } else {
            None
        },
    };
    let body = ui.available_rect_before_wrap();
    // The divider stands where the page shown asks; one turned to below
    // moves it on the next frame.
    let split_for = edit.tab;
    let curves_width = if curves {
        let needs = edit.needs(ui, &rows, subcircuit, &fit_card);
        crate::workbench::layout::LayoutSpec::model_curves_width(body.width(), needs)
    } else {
        0.0
    };
    let split = (body.right() - curves_width).round();
    let left = Rect::from_min_max(body.min, pos2(split, body.bottom()));
    let right = Rect::from_min_max(pos2(split + 1.0, body.top()), body.max);
    ui.painter().rect_filled(body, 0.0, t.color.bg_app);
    if curves_width > 0.0 {
        ui.painter().vline(
            split + 0.5,
            body.y_range(),
            egui::Stroke::new(1.0, t.color.border),
        );
    }
    let messages = cx.wb.messages();
    let mut left_ui = ui.new_child(UiBuilder::new().max_rect(left).id_salt("model-editor-left"));
    left_ui.set_clip_rect(left.intersect(ui.clip_rect()));
    left_ui.spacing_mut().item_spacing = vec2(0.0, 0.0);
    let Some(edit) = cx.state.workspace.editing.as_mut() else {
        return;
    };
    // Each page takes the column's height, on tabs as the view page's are;
    // the curves beside them follow an edit made on any. A problem in the
    // text marks its tab, so it shows while another is open. A model that
    // takes no parameters has none to list, one no bench draws has no curve
    // to give points to, and a page alone stands under no tabs.
    let mut view = std::mem::take(&mut edit.datasheet);
    let mut pages = vec![EditTab::Text];
    let mut tabs = vec![StripTab::new("Text").problem(problem.then_some(Problem::Failure))];
    if !rows.is_empty() {
        let set = rows.iter().filter(|row| row.written.is_some()).count();
        pages.push(EditTab::Parameters);
        tabs.push(StripTab::new("Parameters").count(set));
    }
    if view.has_bench() {
        let points = view.count(edit);
        let tab = StripTab::new("Datasheet");
        pages.push(EditTab::Datasheet);
        tabs.push(if points > 0 { tab.count(points) } else { tab });
    }
    edit.datasheet = view;
    let before = edit.tab;
    if !pages.contains(&edit.tab) {
        edit.tab = EditTab::Text;
    }
    if pages.len() > 1 {
        let current = pages.iter().position(|tab| *tab == edit.tab).unwrap_or(0);
        let asked = DockStrip::new("workbench.models.editor.tabs", "Model pages", &tabs)
            .current(current, true)
            .show(&mut left_ui)
            .tab;
        if let Some(tab) = asked.and_then(|tab| pages.get(tab)) {
            edit.tab = *tab;
        }
    }
    if before == EditTab::Datasheet && edit.tab != before {
        let mut view = std::mem::take(&mut edit.datasheet);
        view.leave(edit);
        edit.datasheet = view;
    }
    let mut points_asked = datasheet::Outcome::default();
    match edit.tab {
        EditTab::Text => {
            if let Some(file) = edit.file_shown() {
                let file = file.to_owned();
                file_bar(&mut left_ui, &file);
            }
            text_page(&mut left_ui, edit, &read, messages);
        }
        EditTab::Parameters => parameters_page(&mut left_ui, edit, &rows, subcircuit),
        EditTab::Datasheet => points_asked = datasheet::show(&mut left_ui, edit, &fit_card),
    }
    let fit_said = {
        let reads = RunReads::of(cx.model);
        let shown = &cx.state.model_curves;
        let make = |text: &str| {
            TextPart {
                edited: EditedText { text, ..drawn },
                fitting: true,
                datasheet: &[],
            }
            .curve_model(&reads, shown)
            .map_err(|none| none.why)
        };
        datasheet::follow_fit(ui.ctx(), edit, &fit_card, &make)
    };
    // The curves, from the text as it stands, or as a fit under way last
    // left it.
    let fitted = edit.datasheet.fit_shown().map(str::to_owned);
    let now = fitted.clone().unwrap_or_else(|| edit.text.to_string());
    if curves_width > 0.0 {
        let mut right_ui = ui.new_child(
            UiBuilder::new()
                .max_rect(right)
                .id_salt("model-editor-right"),
        );
        right_ui.set_clip_rect(right.intersect(ui.clip_rect()));
        if let Some(problem) = read.problems.first() {
            crate::workbench::design_system::empty_state(
                &mut right_ui,
                crate::workbench::design_system::WorkbenchIcon::Results,
                "No curves while the text has a problem",
                &format!("Fix line {} and they come back.", problem.line + 1),
            );
        } else {
            let part = TextPart {
                edited: EditedText {
                    text: &now,
                    ..drawn
                },
                fitting: fitted.is_some(),
                datasheet: &edit.points,
            };
            let reads = RunReads::of(cx.model);
            let curves = &mut cx.state.model_curves;
            let pressed = part.show(&mut right_ui, &reads, curves, edit.datasheet.marked());
            let shown = part.bench(ui.ctx(), &reads, curves);
            // The tab reads the curves before they are drawn beside it.
            if edit.tab == EditTab::Datasheet
                && shown.is_some_and(|shown| edit.datasheet.is_behind(&shown))
            {
                ui.ctx().request_repaint();
            }
            if let Some(pressed) = pressed {
                let mut view = std::mem::take(&mut edit.datasheet);
                view.pick(edit, pressed);
                edit.datasheet = view;
                edit.tab = EditTab::Datasheet;
            }
        }
    }
    if curves_width > 0.0 && edit.tab != split_for {
        ui.ctx().request_repaint();
    }
    ui.allocate_rect(body, egui::Sense::hover());
    points_asked.apply(cx);
    fit_said.apply(cx);
    let workspace = &mut cx.state.workspace;
    if back {
        workspace.show_parts();
        if std::mem::take(&mut workspace.back_to_design) && !workspace.editor_shown {
            cx.wb.activate(crate::workbench::state::Workspace::Design);
        }
    }
    let Some(edit) = workspace.editing.as_mut() else {
        return;
    };
    if let Some(bin) = bin_asked {
        edit.open_bin(bin);
        ui.ctx().request_repaint();
    }
    match asked {
        Some(EditorAction::Undo) => edit.undo(),
        Some(EditorAction::Redo) => edit.redo(),
        // A model never saved goes, asked about first where the reader's
        // own work goes with it; one saved goes back to its saved text and
        // points, which Undo can still take back.
        Some(EditorAction::Discard) if edit.new && edit.has_work() => {
            workspace.switching = Some(Switch::Parts);
        }
        Some(EditorAction::Discard) if edit.new => {
            workspace.editing = None;
            workspace.editor_shown = false;
        }
        Some(EditorAction::Discard) => {
            edit.discard();
        }
        Some(EditorAction::Save) => {
            match super::save::save_edit(&mut cx.state.workspace, cx.model, cx.platform) {
                Ok(EditSave::Saved(said)) => cx.wb.prompt(said),
                Ok(EditSave::Reading) => {}
                // A refusal stays in the corner, with why, until it is
                // dismissed, as any failure of something asked for does.
                Err(refusal) => {
                    cx.model.report_failure("Model not saved", refusal);
                }
            }
        }
        Some(EditorAction::Copy) => {
            let key = edit.key.clone();
            match catalog.part(&key) {
                Some(part) => {
                    copy_part(workspace, catalog, &cx.model.model_library_manager, part);
                }
                None => edit.copy_into_project(),
            }
        }
        None => {}
    }
}

/// The bar over the text that names the file it is written in: a bar's
/// height on the panel's ground and ruled under, as the bias strip beside
/// it is, so the two stand on one line in one tone.
fn file_bar(ui: &mut Ui, file: &str) {
    let t = Tokens::get(ui.ctx());
    let size = vec2(ui.available_width(), compact_page_bar_height(ui));
    let (rect, response) = ui.allocate_exact_size(size, egui::Sense::hover());
    response
        .widget_info(|| egui::WidgetInfo::labeled(egui::WidgetType::Label, ui.is_enabled(), file));
    ui.painter().rect_filled(rect, 0.0, t.color.bg_panel);
    ui.painter().hline(
        rect.x_range(),
        rect.bottom() - 0.5,
        egui::Stroke::new(1.0, t.color.border),
    );
    let inset = rspice_ui_kit::panels::PANEL_INSET;
    let font = theme::sans(tokens::FS_0, FontWeight::Regular);
    let galley = ui
        .painter()
        .layout_no_wrap(file.to_owned(), font, t.color.text_faint);
    let at = pos2(
        (rect.right() - inset - galley.size().x).max(rect.left() + inset),
        rect.top() + (rect.height() - 1.0 - galley.size().y) * 0.5,
    );
    ui.painter()
        .with_clip_rect(rect.intersect(ui.clip_rect()))
        .galley(at, galley, t.color.text_faint);
}

/// The Text tab: the model's text, editable unless the model is read-only,
/// to the column's foot, its problems marked on their lines.
fn text_page(
    ui: &mut Ui,
    edit: &mut ModelEdit,
    read: &WrittenDefinition,
    messages: rspice_app_workbench::workbench::localization::MessageCatalog,
) {
    let t = Tokens::get(ui.ctx());
    let text_size = editor_font::text_size(ui.ctx());
    let line_height = editor_font::line_height(text_size);
    let marks = read
        .problems
        .iter()
        .map(|problem| SourceMark {
            line: problem.line,
            columns: problem.columns.clone(),
            severity: rspice_vocabulary::diagnostics::DiagnosticSeverity::Error,
        })
        .collect::<Vec<_>>();
    let problem_lines = read
        .problems
        .iter()
        .map(|problem| problem.line)
        .collect::<Vec<_>>();
    let edited = std::collections::HashSet::new();
    let font = theme::mono(text_size, FontWeight::Regular);
    let c = t.color;
    let accessible = format!("Text of {}", edit.name);
    let style = VirtualEditorStyle {
        accessible_label: &accessible,
        messages,
        font: font.clone(),
        line_height,
        gutter_width: editor_font::gutter_width(text_size),
        code_left_padding: 8.0,
        background: c.bg_inset,
        hover_background: c.bg_hover,
        active_background: c.accent.gamma_multiply(0.075),
        selection_background: c.accent.gamma_multiply(0.28),
        text: c.text,
        text_dim: c.text_dim,
        text_faint: c.text_faint,
        border: c.border,
        accent: c.accent,
        error: c.err,
        warning: c.warn,
        edited_lines: &edited,
        cross_probe_line: None,
        marks: &marks,
        marks_outdated: false,
        occurrences: &[],
        owner_history: true,
        find_in_files: false,
    };
    // The text fills the page to the column's foot.
    let page = ui.available_rect_before_wrap();
    let mut page_ui = ui.new_child(UiBuilder::new().max_rect(page));
    page_ui.set_clip_rect(page.intersect(ui.clip_rect()));
    page_ui.set_min_size(page.size());
    let mut snapshot = edit.text.clone();
    let output = show_virtual_text_editor(
        &mut page_ui,
        egui::Id::new(("workbench.models.editor.text", &edit.key, edit.bin)),
        &mut snapshot,
        !edit.read_only,
        EditorSyntax::Spice,
        None,
        &style,
        |ui: &Ui,
         row: &rspice_app_workbench::workbench::text_editor::virtual_text_editor::LayoutRow<'_>,
         font: FontId| {
            let line = row.line();
            let _ = ui;
            row.shown_part(&line, card_job(&line, font, &c))
        },
        |line| problem_lines.contains(&line).then_some(Problem::Failure),
        |_| None,
    );
    ui.advance_cursor_after_rect(page);
    match output.unanswered_history {
        Some(StandardCommand::Undo) => edit.undo(),
        Some(StandardCommand::Redo) => edit.redo(),
        _ if output.changed => {
            let joins = output.joins_last_step && edit.redo.is_empty() && !edit.undo.is_empty();
            if !joins {
                edit.undo.push(edit.step());
            }
            edit.redo.clear();
            edit.text = snapshot;
        }
        _ => {}
    }
}

/// The Parameters tab: the model's parameters in their table to the
/// column's foot, a value typed into it written into the text.
fn parameters_page(ui: &mut Ui, edit: &mut ModelEdit, rows: &[ParameterRow], subcircuit: bool) {
    let named = |name: &str| rows.iter().position(|row| row.name == name);
    let editor = edit
        .editing
        .as_mut()
        .filter(|_| !edit.read_only)
        .and_then(|open| {
            Some(CellEditor {
                row: named(&open.parameter)?,
                column: 1,
                text: &mut open.typed,
                focus: std::mem::take(&mut open.focus),
            })
        });
    let hint = editor
        .as_ref()
        .and_then(|open| rows[open.row].default.as_deref());
    let response = super::detail::parameter_table(
        ui,
        rows,
        &mut edit.table,
        editor.map(|editor| (editor, hint)),
        subcircuit,
    );
    if let Some((open, outcome)) = response.take_closed(&mut edit.editing)
        && outcome != EditOutcome::Cancel
        && open.typed.trim() != open.written.trim()
        && let Some(row) = named(&open.parameter)
    {
        let text = edit.text.to_string();
        let changed = set_parameter(
            &text,
            subcircuit,
            &rows[row],
            &deck_number_spelling(&open.typed),
        );
        if changed != text {
            edit.replace_text(changed);
        }
    }
    if let Some((row, 1)) = response.edit
        && !edit.read_only
        && let Some(parameter) = rows.get(row)
    {
        let written = parameter
            .written
            .as_ref()
            .map_or_else(String::new, |written| shown_number_spelling(&written.text));
        edit.editing = Some(OpenValue {
            parameter: parameter.name.clone(),
            typed: written.clone(),
            written,
            focus: true,
        });
    }
    if edit.editing.is_some() {
        keep_escape(ui);
    }
}

/// Escape in a table's open cell drops what was typed there, and is no
/// shortcut of the page's.
pub(super) fn keep_escape(ui: &Ui) {
    if let Some(cell) = ui.memory(|memory| memory.focused())
        && let Some(cell) = ui.ctx().read_response(cell)
    {
        report_escape_owner(&cell);
    }
}

/// The bar's path after Parts: the model's name, then what it is. Without
/// a name it is the path's mark alone, before a control that names the
/// model; with an empty one, what stands after that control.
fn crumb(ui: &mut Ui, name: Option<&str>, kind: &str) {
    let t = Tokens::get(ui.ctx());
    let faint = theme::sans(tokens::FS_1, FontWeight::Regular);
    let mut pieces = Vec::new();
    if name != Some("") {
        pieces.push(("\u{203a}  ", faint.clone(), t.color.text_faint));
    }
    if let Some(name) = name {
        pieces.push((
            name,
            theme::mono(tokens::FS_1, FontWeight::SemiBold),
            t.color.text,
        ));
        pieces.push(("  \u{b7}  ", faint.clone(), t.color.text_faint));
        pieces.push((kind, faint, t.color.text_dim));
    }
    let mut job = LayoutJob::default();
    for (text, font_id, color) in pieces {
        job.append(
            text,
            0.0,
            TextFormat {
                font_id,
                color,
                valign: egui::Align::Center,
                ..Default::default()
            },
        );
    }
    ui.add(egui::Label::new(job).selectable(false));
}

/// The open size bin's name on the bar, with a list of the others, each
/// with the sizes it is for: the lengths of all of them start at one place,
/// and so do the widths. Returns the one picked.
fn bin_choice(ui: &mut Ui, bins: &[String], sizes: &[String], open: usize) -> Option<usize> {
    let sizes = &size_columns(sizes);
    let name = bins.iter().map(|bin| bin.chars().count()).max();
    let name = name.unwrap_or_default();
    let whole = bins
        .iter()
        .zip(sizes)
        .map(|(bin, sizes)| format!("{bin:<name$}   {sizes}"))
        .collect::<Vec<_>>();
    let width = compact_select_mono_width(ui, &whole);
    compact_select_mono_with_details(
        ui,
        "workbench.models.editor.bin",
        "Size bin",
        bins.get(open).map_or("", String::as_str),
        bins,
        sizes,
        width,
    )
    .picked
}

/// What each of the `sizes` of [`sizes_of`] says, one axis under another in
/// a mono face.
fn size_columns(sizes: &[String]) -> Vec<String> {
    let axes = |sizes: &str| sizes.split(", ").map(str::to_owned).collect::<Vec<_>>();
    let rows = sizes.iter().map(|sizes| axes(sizes)).collect::<Vec<_>>();
    let width = |axis: usize| {
        let said = rows.iter().filter_map(|row| row.get(axis));
        said.map(|said| said.chars().count()).max().unwrap_or(0)
    };
    rows.iter()
        .map(|row| {
            let padded = row.iter().enumerate();
            let padded = padded.map(|(axis, said)| format!("{said:<0$}", width(axis)));
            padded.collect::<Vec<_>>().join("  ").trim_end().to_owned()
        })
        .collect()
}

/// The lengths, the widths and the fin counts the size bin `read` is for;
/// empty where its card gives none as numbers.
fn sizes_of(read: &WrittenDefinition) -> String {
    let value = |name: &str| {
        let mut written = read.parameters.iter();
        written
            .find(|written| written.name.eq_ignore_ascii_case(name))
            .and_then(|written| written.value)
    };
    let mut sizes = Vec::new();
    for (axis, min, max, unit) in [
        ("L", "lmin", "lmax", Some("\u{b5}m")),
        ("W", "wmin", "wmax", Some("\u{b5}m")),
        ("NFIN", "nfinmin", "nfinmax", None),
    ] {
        let range = ModelBinAxisRange {
            min: value(min),
            max: value(max),
        };
        if let Some(text) = bin_range_text(range, unit) {
            sizes.push(format!("{axis} {text}"));
        }
    }
    sizes.join(", ")
}

/// What the model is, after its name on the bar.
fn card_kind_line(edit: &ModelEdit, read: &WrittenDefinition) -> String {
    if edit.subcircuit {
        return "Subcircuit".to_owned();
    }
    read.spice_type
        .as_deref()
        .and_then(|kind| card::reference(kind, read.level))
        .map_or_else(
            || {
                read.spice_type
                    .clone()
                    .unwrap_or_else(|| "Model".to_owned())
            },
            |reference| reference.label.to_owned(),
        )
}

/// What the bar reports at its right end: a problem first, then whether
/// the text is saved.
fn report(edit: &ModelEdit, read: &WrittenDefinition) -> (String, Option<Problem>) {
    if let Some(problem) = read.problems.first() {
        let more = match read.problems.len() {
            1 => String::new(),
            2 => " The text has one more problem.".to_owned(),
            count => format!(" The text has {} more problems.", count - 1),
        };
        return (
            format!("Line {}: {}.{more}", problem.line + 1, problem.message),
            Some(Problem::Failure),
        );
    }
    if edit.read_only && !edit.unsaved() {
        return ("Read-only".to_owned(), None);
    }
    if edit.new {
        return ("Not saved yet".to_owned(), None);
    }
    if edit.unsaved() {
        ("Unsaved changes".to_owned(), None)
    } else {
        ("Saved".to_owned(), None)
    }
}

/// `text`, a card or a subcircuit when `subcircuit`, with `parameter` set to
/// `value`: where the card writes it, in place; where it does not, added at
/// the end of the card itself, before any comment.
pub(super) fn set_parameter(
    text: &str,
    subcircuit: bool,
    parameter: &ParameterRow,
    value: &str,
) -> String {
    if let Some(written) = &parameter.written {
        let (Some(before), Some(after)) =
            (text.get(..written.span.start), text.get(written.span.end..))
        else {
            return text.to_owned();
        };
        return if value.is_empty() {
            format!("{before}{after}")
        } else {
            format!("{before}{}={value}{after}", written.name)
        };
    }
    let (before, after) = text.split_at(card::written_definition(text, subcircuit).end);
    if value.is_empty() || before.is_empty() {
        return text.to_owned();
    }
    let before = before.trim_end();
    let gap = if before.ends_with('(') { "" } else { " " };
    format!("{before}{gap}{}={value}{after}", parameter.name)
}

/// One line of a part's text, coloured: its dot word, its parameters'
/// names, their values and its comments each in their own ink.
pub(crate) fn card_job(line: &str, font: FontId, c: &Palette) -> LayoutJob {
    let mut job = LayoutJob::default();
    let put = |job: &mut LayoutJob, text: &str, color| {
        job.append(
            text,
            0.0,
            TextFormat {
                font_id: font.clone(),
                color,
                ..Default::default()
            },
        );
    };
    let trimmed = line.trim_start();
    if trimmed.starts_with('*') {
        put(&mut job, line, c.text_faint);
        return job;
    }
    let (code, comment) = match line.find(';') {
        Some(at) => (&line[..at], &line[at..]),
        None => (line, ""),
    };
    let mut rest = code;
    let mut first = true;
    while !rest.is_empty() {
        let space = rest.len() - rest.trim_start().len();
        if space > 0 {
            put(&mut job, &rest[..space], c.text);
            rest = &rest[space..];
            continue;
        }
        let end = rest
            .find(|ch: char| ch.is_whitespace() || ch == '(' || ch == ')')
            .map_or(rest.len(), |at| at.max(1));
        let word = &rest[..end];
        if first && (word.starts_with('.') || word == "+") {
            put(
                &mut job,
                word,
                if word == "+" { c.text_faint } else { c.accent },
            );
        } else if word == "(" || word == ")" {
            put(&mut job, word, c.text_faint);
        } else if let Some(equals) = word.find('=') {
            put(&mut job, &word[..equals], c.text_dim);
            put(&mut job, "=", c.text_faint);
            put(&mut job, &word[equals + 1..], c.text);
        } else {
            put(&mut job, word, c.text);
        }
        first = false;
        rest = &rest[end..];
    }
    if !comment.is_empty() {
        put(&mut job, comment, c.text_faint);
    }
    if job.text.is_empty() {
        put(&mut job, "", c.text);
    }
    job
}

#[cfg(test)]
mod tests {
    use super::*;

    fn set(text: &str, name: &str, value: &str) -> String {
        let read = card::written_definition(text, false);
        let rows = card::parameter_rows(&read, false);
        let row = rows.iter().find(|row| row.name == name).expect(name);
        set_parameter(text, false, row, value)
    }

    #[test]
    fn a_parameter_the_card_leaves_out_is_added_to_the_card_and_not_to_a_comment() {
        for (text, now) in [
            (
                ".model D1 D(IS=1n) ; fast diode (new)",
                ".model D1 D(IS=1n RS=5) ; fast diode (new)",
            ),
            (
                ".model D1 D IS=1n ; fast diode",
                ".model D1 D IS=1n RS=5 ; fast diode",
            ),
            (
                ".model D1 D(IS=1n)\n* a note (of mine)\n",
                ".model D1 D(IS=1n RS=5)\n* a note (of mine)\n",
            ),
            (".model D1 D IS={a*(b+1)}", ".model D1 D IS={a*(b+1)} RS=5"),
            (".model D1 D()", ".model D1 D(RS=5)"),
        ] {
            assert_eq!(set(text, "RS", "5"), now);
            let read = card::written_definition(now, false);
            assert!(read.parameters.iter().any(|written| written.name == "RS"));
        }
    }

    #[test]
    fn a_parameter_is_changed_where_the_card_writes_it() {
        let text = "* note\n.model X VDMOS(pchan Vto={-2 *\n+ k} Rds = 1meg)\n";
        assert_eq!(
            set(".model Q NPN(BF 20 IS=1f)", "BF", "30"),
            ".model Q NPN(BF=30 IS=1f)"
        );
        assert_eq!(set(text, "PCHAN", "0"), text.replace("pchan", "pchan=0"));
        assert_eq!(
            set(text, "RDS", "2meg"),
            text.replace("Rds = 1meg", "Rds=2meg")
        );
        assert_eq!(
            set(text, "VTO", "-3"),
            "* note\n.model X VDMOS(pchan Vto=-3 Rds = 1meg)\n"
        );
    }
}
