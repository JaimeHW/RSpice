//! Find: one tool over the whole design, as KiCad's Find and Virtuoso's
//! Search are.
//!
//! The Navigator's search box is its field. Every instance whose name,
//! value, parameter or master matches, every net label or bus whose name
//! does and every note whose text does, is a hit, in the design's root cell
//! view and in every cell view placed below it, read-only ones included.
//! [`found_objects`] makes the hits, with the nets, sheets and sources found
//! beside them, into the rows the Navigator lists. Enter and F3 step through
//! the rows; each opens its cell view and sheet, selects the object and
//! centres it. Unfolded, the Replace row replaces the hits that are ticked,
//! as one undo step however many cell views they are in, and nothing changes
//! anywhere unless every new name in every one of them is legal. A master, a
//! bus or a note is found, never replaced.

use std::collections::{BTreeSet, HashMap};
use std::sync::Arc;

use rspice_design::schematic::document::SchematicDocument;
use rspice_design::schematic::find_replace::{
    FindField, FindMatch, FindOptions, FindQuery, FindTargets, Replacement, find_in_document,
};
use rspice_design::schematic::selection::Selection;
use rspice_vocabulary::quantity::{QuantityPresentationPolicy, UiNumberLocale};

use crate::properties::PropertyEditorSchema;
use crate::schematic::view::sheet_visibility::object_is_on_active_sheet;
use crate::state::workspace::DocumentOccurrence;
use crate::state::{CellViewRef, InstancePath, Point, SheetId};
use crate::workbench::app::actions::property_edit::FieldReader;
use crate::workbench::app::actions::workspace::sync_active_schematic;
use crate::workbench::app_state::Model;
use crate::workbench::design::navigator::hierarchy_tree::{
    open_occurrence, requested_reference, sheets_stamp,
};
use crate::workbench::design::navigator::select_net;
use crate::workbench::framework::requests::{SheetRequest, ShowOnSchematic};
use crate::workbench::slots::{DesignState, RunsState};
use crate::workbench::state::WorkbenchSession;

pub mod found_objects;

use found_objects::{Found, FoundKey, FoundObjects};

/// Find's draft. It outlives one search, as a find box does; the text it
/// finds is the Navigator's search box.
#[derive(Debug, Clone, Default)]
pub struct FindState {
    /// Whether the Replace row is unfolded under the hits' band.
    pub replacing: bool,
    pub replace: String,
    pub options: FindOptions,
    /// The row Enter, F3 or a click last showed.
    pub(crate) current: Option<FoundKey>,
    /// Where that row stands among the rows it was last looked up in.
    current_at: Option<(Arc<FoundObjects>, FoundKey, Option<usize>)>,
    /// The current row the list last brought into view.
    in_view: Option<FoundKey>,
    /// The hits the reader unticked, which Replace leaves alone.
    pub(crate) unticked: BTreeSet<HitKey>,
    /// The text and options the ticks and the current hit belong to.
    searched: Option<(String, FindOptions)>,
    /// The rows the Navigator shows, with what they were read from.
    shown: Option<(ObjectsRead, Arc<FoundObjects>)>,
    /// What the parts' forms call the fields of the rows drawn so far.
    fields: Option<(Arc<FoundObjects>, FieldNames)>,
    /// Whether the sheet in view draws a hit of the rows beside it.
    on_sheet: Option<(Arc<FoundObjects>, Option<SheetId>, bool)>,
    /// What stands against replacing them, with what it was read from.
    refused: Option<(RefusalRead, Option<String>)>,
}

/// What a part's form calls the field of a row, by the row.
type FieldNames = HashMap<usize, Option<String>>;

/// Every hit of a search, or why the text cannot be searched for, shared by
/// the frames that show it.
pub type ShownHits = Arc<Result<Vec<DocumentMatches>, String>>;

/// Everything the rows of a search are read from: the texts and options,
/// where the design is entered, and the stamp of every drawing, of its
/// sheets and stimuli, and of what makes one read-only. Equal reads find
/// equal rows.
#[derive(Debug, Clone, PartialEq, Eq)]
struct ObjectsRead {
    find: String,
    replace: String,
    replacing: bool,
    options: FindOptions,
    active: CellViewRef,
    occurrence: DocumentOccurrence,
    drawings: u64,
    sheets: u64,
    stimuli: u64,
    read_only: (bool, bool, u64, crate::state::write_policy::LiveEditing),
}

impl ObjectsRead {
    fn of(find: &str, form: &FindState, model: &Model) -> Self {
        let content = &model.workspace.content;
        // A drag stamps the drawing anew with every move of the pointer and
        // renames nothing: what was found before it stands until the drop.
        let held = form
            .shown
            .as_ref()
            .filter(|_| model.canvas_gesture_in_progress());
        Self {
            find: find.to_owned(),
            replace: form.replace.clone(),
            replacing: form.replacing,
            options: form.options,
            active: content.active_schematic_reference(),
            occurrence: content.active_occurrence_or_root(),
            drawings: held.map_or_else(|| drawings_stamp(model), |(read, _)| read.drawings),
            sheets: sheets_stamp(model),
            stimuli: content.stimulus_library.stamp(),
            read_only: (
                model.safe_mode.project_read_only(),
                model.schematic_edit_read_only(),
                model.library_manager.catalog().stamp(),
                model.live.clone(),
            ),
        }
    }
}

/// A stamp of every drawing the project holds, which any edit of one changes.
pub(crate) fn drawings_stamp(model: &Model) -> u64 {
    use std::hash::{BuildHasher, BuildHasherDefault};
    // Every buffer folds in alike, so the map's order does not matter;
    // a stamp names one content for the life of the process.
    let hasher = BuildHasherDefault::<std::collections::hash_map::DefaultHasher>::default();
    model.workspace.content.schematic_buffers.iter().fold(
        model.schematic.editor_ref().design.content_stamp(),
        |fold, (key, buffer)| fold ^ hasher.hash_one((key, buffer.content_stamp())),
    )
}

/// Everything the refusal of a replacement is read from. The hits hold what
/// is searched for, what replaces it and the drawings.
#[derive(Debug, Clone)]
struct RefusalRead {
    found: ShownHits,
    unticked: BTreeSet<HitKey>,
    edit_in_progress: bool,
    locale: UiNumberLocale,
    policy: QuantityPresentationPolicy,
}

impl RefusalRead {
    fn same(&self, other: &Self) -> bool {
        Arc::ptr_eq(&self.found, &other.found)
            && self.unticked == other.unticked
            && self.edit_in_progress == other.edit_in_progress
            && self.locale == other.locale
            && self.policy == other.policy
    }
}

/// One hit, across frames: which text of which object of which cell view.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
pub struct HitKey {
    cell_view: String,
    object_id: u64,
    field: FindField,
}

/// The hits in one cell view.
#[derive(Debug, Clone)]
pub struct DocumentMatches {
    pub(crate) reference: CellViewRef,
    pub(crate) key: String,
    pub path: String,
    /// Whether nothing in the cell view may change, so Replace passes it by.
    pub read_only: bool,
    pub matches: Vec<FindMatch>,
}

impl DocumentMatches {
    pub fn hit_key(&self, found: &FindMatch) -> HitKey {
        HitKey {
            cell_view: self.key.clone(),
            object_id: found.object_id,
            field: found.field.clone(),
        }
    }
}

impl FindState {
    /// Whether Replace changes `found` of `document`.
    pub(crate) fn ticks(&self, document: &DocumentMatches, found: &FindMatch) -> bool {
        replaceable(document, found) && !self.unticked.contains(&document.hit_key(found))
    }

    /// Tick or untick a hit of the search for `find`.
    pub fn toggle_tick(&mut self, find: &str, key: HitKey) {
        self.follow(find);
        if !self.unticked.remove(&key) {
            self.unticked.insert(key);
        }
    }

    /// Start the ticks and the current hit afresh when the search is not
    /// the one they were made in: an untick belongs to its search, as a
    /// dismissed result does in VS Code's search and replace.
    pub(crate) fn follow(&mut self, find: &str) {
        let same = self
            .searched
            .as_ref()
            .is_some_and(|(text, options)| text == find && *options == self.options);
        if !same {
            self.forget_hits();
            self.searched = Some((find.to_owned(), self.options));
        }
    }

    /// Forget the ticks and the current hit, as when the project they were
    /// made in goes away.
    pub fn forget_hits(&mut self) {
        self.current = None;
        self.current_at = None;
        self.in_view = None;
        self.unticked.clear();
        self.searched = None;
    }

    /// Start a fresh find that keeps only the Replace text: options, ticks,
    /// the current hit and the hits shown all go.
    pub(crate) fn restart_keeping_replace(&mut self) {
        let replace = std::mem::take(&mut self.replace);
        *self = Self {
            replace,
            ..Self::default()
        };
    }

    /// Where the current row stands among `found`, counting from zero.
    pub(crate) fn current_position(&mut self, found: &Arc<FoundObjects>) -> Option<usize> {
        let current = self.current.as_ref()?;
        if let Some((rows, key, at)) = &self.current_at
            && Arc::ptr_eq(rows, found)
            && key == current
        {
            return *at;
        }
        let at = found.position(current);
        self.current_at = Some((Arc::clone(found), current.clone(), at));
        at
    }

    /// What the form of the part on `row` calls the field found, which `read`
    /// works out the first time the row is drawn.
    pub(crate) fn field_name(
        &mut self,
        found: &Arc<FoundObjects>,
        row: usize,
        read: impl FnOnce() -> Option<String>,
    ) -> Option<String> {
        let fields = match &mut self.fields {
            Some((of, fields)) if Arc::ptr_eq(of, found) => fields,
            stale => &mut stale.insert((Arc::clone(found), HashMap::new())).1,
        };
        fields.entry(row).or_insert_with(read).clone()
    }

    /// The current row, the first time it is asked for since it became
    /// current: the list scrolls to it once, and the reader scrolls freely
    /// from there.
    pub(crate) fn take_into_view(&mut self, position: Option<usize>) -> Option<usize> {
        if self.in_view == self.current {
            return None;
        }
        self.in_view.clone_from(&self.current);
        position
    }
}

/// Whether Replace can change `found`: a text Replace edits, in a cell view
/// that may change.
pub(crate) fn replaceable(document: &DocumentMatches, found: &FindMatch) -> bool {
    !document.read_only && found.field.replaceable()
}

/// Every hit in `found`, in the order Enter steps through them.
pub(crate) fn hits(
    found: &[DocumentMatches],
) -> impl Iterator<Item = (&DocumentMatches, &FindMatch)> {
    found
        .iter()
        .flat_map(|document| document.matches.iter().map(move |found| (document, found)))
}

/// Every hit of `find` under the form's options, cell view by cell view,
/// the design's root first; or why the text cannot be searched for.
pub fn find_hits(
    find: &str,
    form: &FindState,
    model: &Model,
) -> Result<Vec<DocumentMatches>, String> {
    let query = query_of(find, form)?;
    Ok(hits_in(&documents_in_design(model), &query, model))
}

fn query_of(find: &str, form: &FindState) -> Result<FindQuery, String> {
    if find.is_empty() {
        return Err("Type the text to find in the search field.".to_owned());
    }
    FindQuery::new(find, &form.replace, form.options, FindTargets::default())
}

fn hits_in(
    drawings: &[(CellViewRef, InstancePath)],
    query: &FindQuery,
    model: &Model,
) -> Vec<DocumentMatches> {
    let mut found = Vec::new();
    for (reference, _) in drawings {
        let Some(document) = document_for(model, reference) else {
            continue;
        };
        let matches = find_in_document(document, query, |_| true);
        if !matches.is_empty() {
            found.push(DocumentMatches {
                read_only: read_only(model, reference),
                key: reference.key(),
                path: reference.display_path(),
                reference: reference.clone(),
                matches,
            });
        }
    }
    found
}

/// Everything `find` finds, as the rows the Navigator lists. It asks for
/// them every frame while its search box holds text: they are found again
/// only once the search or anything they are read from changes.
pub fn shown_objects(find: &str, form: &mut FindState, model: &Model) -> Arc<FoundObjects> {
    let read = ObjectsRead::of(find, form, model);
    if let Some((shown, found)) = &form.shown
        && *shown == read
    {
        return Arc::clone(found);
    }
    let query = query_of(find, form);
    let drawings = documents_in_design(model);
    let hits = query
        .as_ref()
        .map(|query| hits_in(&drawings, query, model))
        .map_err(Clone::clone);
    let projection = model.design_projection_through_gesture().ok();
    let found = Arc::new(found_objects::found_objects(
        model,
        projection.as_deref(),
        query.as_ref().ok(),
        drawings,
        Arc::new(hits),
        form.replacing,
    ));
    form.shown = Some((read, Arc::clone(&found)));
    found
}

/// Why Find next and Find previous would show no hit of `find`: the search
/// cannot be read, or nothing matches it. Read from the rows the Navigator
/// found for the same search over the same drawings, never found here; with
/// none to read it says nothing, and the press answers.
pub fn find_step_refusal(find: &str, form: &FindState, model: &Model) -> Option<String> {
    let (read, found) = form.shown.as_ref()?;
    if *read != ObjectsRead::of(find, form, model) {
        return None;
    }
    match found.hits.as_ref() {
        Err(reason) => Some(reason.clone()),
        Ok(_) if found.rows.is_empty() => Some(format!("Nothing matches {find}.")),
        Ok(_) => None,
    }
}

/// Whether the sheet in view draws a hit of `found`: whether Select all hits
/// can select anything from here.
pub(crate) fn hit_on_this_sheet(
    form: &mut FindState,
    model: &Model,
    found: &Arc<FoundObjects>,
) -> bool {
    let sheet = model.active_sheet_id();
    if let Some((read, on, answer)) = &form.on_sheet
        && Arc::ptr_eq(read, found)
        && *on == sheet
    {
        return *answer;
    }
    let active = model.workspace.content.active_schematic_reference().key();
    let answer = (found.hits.as_ref().as_ref()).is_ok_and(|texts| {
        hits(texts).any(|(document, found)| {
            document.key.eq_ignore_ascii_case(&active)
                && object_is_on_active_sheet(model, found.object_id)
        })
    });
    form.on_sheet = Some((Arc::clone(found), sheet, answer));
    answer
}

/// Why Select all hits selects nothing.
pub(crate) const NO_HIT_ON_THIS_SHEET: &str = "No hit is on this sheet.";

/// The cell views Find reaches, each once with the first occurrence that
/// places it: the root of the design the canvas is in, then every cell view
/// placed below it. The cell view in front is reached even when it was
/// opened on its own.
fn documents_in_design(model: &Model) -> Vec<(CellViewRef, InstancePath)> {
    let content = &model.workspace.content;
    let active = content.active_schematic_reference();
    let root = content.active_occurrence_or_root().root;
    let root = if document_for(model, &root).is_some() {
        root
    } else {
        active.clone()
    };
    let mut seen = BTreeSet::from([root.key()]);
    let mut order = vec![(root, InstancePath::root())];
    let mut next = 0;
    while let Some((reference, path)) = order.get(next).cloned() {
        next += 1;
        let Some(document) = document_for(model, &reference) else {
            continue;
        };
        for component in &document.components {
            let Some(binding) = component.library_cell.as_ref() else {
                continue;
            };
            let child = requested_reference(binding);
            if document_for(model, &child).is_none() || seen.contains(&child.key()) {
                continue;
            }
            let Ok(occurrence) = path.child(&component.name) else {
                continue;
            };
            seen.insert(child.key());
            order.push((child, occurrence));
        }
    }
    if !seen.contains(&active.key()) {
        order.insert(0, (active, content.occurrence_path()));
    }
    order
}

pub(crate) fn document_for<'a>(
    model: &'a Model,
    reference: &CellViewRef,
) -> Option<&'a SchematicDocument> {
    if *reference == model.workspace.content.active_schematic_reference() {
        Some(model.schematic.document())
    } else {
        model
            .workspace
            .content
            .schematic_buffers
            .get(&reference.key())
            .map(|buffer| buffer.document())
    }
}

fn read_only(model: &Model, reference: &CellViewRef) -> bool {
    model.drawing_read_only(reference)
        || (*reference == model.workspace.content.active_schematic_reference()
            && model.schematic_edit_read_only())
}

/// Where `found` is drawn in `document`.
fn hit_position(document: &SchematicDocument, found: &FindMatch) -> Option<Point> {
    match found.field {
        FindField::NetLabel => document
            .net_labels
            .iter()
            .find(|label| label.id == found.object_id)
            .map(|label| label.pos),
        FindField::Bus => document
            .buses
            .iter()
            .find(|bus| bus.id == found.object_id)
            .and_then(|bus| bus.points.first().copied()),
        FindField::Note => document
            .design_notes
            .iter()
            .find(|note| note.id == found.object_id)
            .map(|note| note.pos),
        _ => document
            .components
            .iter()
            .find(|component| component.id == found.object_id)
            .map(|component| component.pos),
    }
}

/// Show one row: open its cell view where the design places it, unless it
/// is the one in front, then bring forward the sheet that draws the object,
/// select it and centre on it.
pub(crate) fn show_found(
    design: &mut DesignState,
    model: &mut Model,
    wb: &mut WorkbenchSession,
    runs: &RunsState,
    found: &FoundObjects,
    index: usize,
) -> bool {
    let Some(row) = found.rows.get(index) else {
        return false;
    };
    let drawing = &found.drawings[row.drawing];
    let active = model.workspace.content.active_schematic_reference();
    if !drawing.key.eq_ignore_ascii_case(&active.key()) {
        open_occurrence(design, model, wb, runs, &drawing.occurrence);
    }
    let document = document_for(model, &drawing.reference);
    let mut selection = Selection::default();
    let shown = match (&row.found, found.text(row)) {
        (Found::Net(net), _) => {
            let net = &drawing.nets[*net];
            let parts = net
                .terminals
                .iter()
                .map(|terminal| terminal.component_id)
                .collect::<Vec<_>>();
            return select_net(
                design,
                model,
                wb,
                runs,
                &[net.name.as_str()],
                &net.wire_ids,
                &parts,
            );
        }
        (Found::Sheet(sheet), _) => {
            wb.outbox.push(SheetRequest::Open(*sheet));
            return true;
        }
        (_, Some((_, hit))) => {
            select_hit(&mut selection, hit);
            document
                .and_then(|document| hit_position(document, hit))
                .map(|point| (hit.object_id, point))
        }
        (Found::Part { id, .. }, None) => {
            selection.select_component(*id);
            document
                .and_then(|document| document.components.iter().find(|part| part.id == *id))
                .map(|part| (*id, part.pos))
        }
        (Found::Text(_), None) => None,
    };
    let Some((object, point)) = shown else {
        // An object the drawing lost since the search ran.
        model.report_failure(
            "Hit not shown",
            format!(
                "The object is no longer in {}.",
                drawing.reference.display_path()
            ),
        );
        return false;
    };
    let sheet = model
        .workspace
        .content
        .design_management
        .sheet_catalog(&drawing.key)
        .filter(|catalog| catalog.sheets().len() > 1)
        .and_then(|catalog| catalog.sheet_for_object(object));
    design
        .navigation_parts(model, wb, runs)
        .show_on_schematic(ShowOnSchematic {
            cell_view: drawing.reference.clone(),
            sheet,
            point,
            selection,
        })
}

/// Add the object that owns `found` to `selection`.
fn select_hit(selection: &mut Selection, found: &FindMatch) {
    match found.field {
        FindField::NetLabel => selection.select_net_label(found.object_id),
        FindField::Bus => selection.select_bus(found.object_id),
        FindField::Note => selection.select_design_note(found.object_id),
        _ => selection.select_component(found.object_id),
    }
}

/// Step to the row after the current one (`forward`) or before it, wrapping
/// at the ends, and show it. With no current row the first or the last is
/// shown.
pub(crate) fn step_hit(
    design: &mut DesignState,
    model: &mut Model,
    wb: &mut WorkbenchSession,
    runs: &RunsState,
    find: &str,
    forward: bool,
) {
    design.find_replace.follow(find);
    let found = shown_objects(find, &mut design.find_replace, model);
    if let Err(reason) = found.hits.as_ref() {
        wb.prompt_warning(reason.clone());
        return;
    }
    let count = found.rows.len();
    if count == 0 {
        wb.prompt(format!("Nothing matches {find}."));
        return;
    }
    let next = match (design.find_replace.current_position(&found), forward) {
        (Some(at), true) => (at + 1) % count,
        (Some(at), false) => (at + count - 1) % count,
        (None, true) => 0,
        (None, false) => count - 1,
    };
    design.find_replace.current = found.key(next);
    show_found(design, model, wb, runs, &found, next);
}

/// Select every hit the sheet in view draws, and say how many more lie on
/// other sheets or in other cell views, where nothing can be selected from
/// here.
pub(crate) fn select_all_hits(
    model: &mut Model,
    wb: &mut WorkbenchSession,
    found: &[DocumentMatches],
) {
    let active = model.workspace.content.active_schematic_reference().key();
    let mut selection = Selection::default();
    let mut elsewhere = 0;
    for (document, found) in hits(found) {
        if document.key.eq_ignore_ascii_case(&active)
            && object_is_on_active_sheet(&*model, found.object_id)
        {
            select_hit(&mut selection, found);
        } else {
            elsewhere += 1;
        }
    }
    let selected = selection.count();
    let editor = &mut model.schematic.session.editor;
    editor.net_highlight.clear();
    editor.selection = selection;
    wb.prompt(match (selected, elsewhere) {
        (0, _) => NO_HIT_ON_THIS_SHEET.to_owned(),
        (selected, 0) => format!(
            "Selected {selected} {}.",
            plural(selected, "object", "objects")
        ),
        (selected, elsewhere) => format!(
            "Selected {selected} {}; {elsewhere} more {} on other sheets or cell views.",
            plural(selected, "object", "objects"),
            plural(elsewhere, "hit is", "hits are"),
        ),
    });
}

/// The ticked hits of the cell views that may change, cell view by cell
/// view.
fn ticked(form: &FindState, found: &[DocumentMatches]) -> Vec<(CellViewRef, Vec<FindMatch>)> {
    found
        .iter()
        .filter_map(|document| {
            let matches = document
                .matches
                .iter()
                .filter(|found| form.ticks(document, found))
                .cloned()
                .collect::<Vec<_>>();
            (!matches.is_empty()).then(|| (document.reference.clone(), matches))
        })
        .collect()
}

/// Why Replace would be refused, or `None`. It is a pure reading of the
/// hits, so the Replace row states it, with the button disabled, before
/// anyone presses it.
pub fn replace_refusal(
    form: &FindState,
    found: &Result<Vec<DocumentMatches>, String>,
    edit_in_progress: bool,
    model: &Model,
    reader: FieldReader<'_>,
) -> Option<String> {
    prepare_replacements(form, found, edit_in_progress, model, reader).err()
}

/// [`replace_refusal`], for the Navigator, which asks every frame while the
/// Replace row is unfolded: every ticked value is typed into its part again
/// only once something that decides it changes.
pub fn shown_replace_refusal(
    form: &mut FindState,
    found: &ShownHits,
    edit_in_progress: bool,
    model: &Model,
    reader: FieldReader<'_>,
) -> Option<String> {
    let read = RefusalRead {
        found: Arc::clone(found),
        unticked: form.unticked.clone(),
        edit_in_progress,
        locale: reader.locale,
        policy: model.preferences.quantity_presentation_policy(),
    };
    if let Some((refused, reason)) = &form.refused
        && refused.same(&read)
    {
        return reason.clone();
    }
    let reason = replace_refusal(form, found, edit_in_progress, model, reader);
    form.refused = Some((read, reason.clone()));
    reason
}

/// What replacing the ticked hits makes of each cell view, or why it is
/// refused.
fn prepare_replacements(
    form: &FindState,
    found: &Result<Vec<DocumentMatches>, String>,
    edit_in_progress: bool,
    model: &Model,
    reader: FieldReader<'_>,
) -> Result<Vec<(CellViewRef, Replacement)>, String> {
    let found = found.as_ref().map_err(Clone::clone)?;
    if found.is_empty() {
        return Err("Nothing matches.".to_owned());
    }
    if edit_in_progress {
        return Err("Finish or cancel the edit in progress first.".to_owned());
    }
    let edits = ticked(form, found);
    if edits.is_empty() {
        return Err(if found.iter().all(|document| document.read_only) {
            "Every hit is in a read-only cell view.".to_owned()
        } else if !hits(found).any(|(document, found)| replaceable(document, found)) {
            "No hit is a name, value or label Replace can change.".to_owned()
        } else {
            "Tick the hits to replace.".to_owned()
        });
    }
    let several = edits.len() > 1;
    edits
        .into_iter()
        .filter_map(|(reference, matches)| {
            let source = document_for(model, &reference)?;
            let prepared = Replacement::prepare(source, &matches, &|part, edits| {
                reader.edited(model, part, edits)
            });
            Some(match prepared {
                Ok(replacement) => Ok((reference, replacement)),
                Err(refused) if several => Err(format!("{}: {refused}", reference.display_path())),
                Err(refused) => Err(refused),
            })
        })
        .collect()
}

/// Replace the ticked hits of `find`: one undo step, wherever they are, that
/// Undo takes back whichever drawing is in front.
/// Every cell view is checked before anything changes. Returns how many
/// texts changed and in how many cell views.
pub fn replace_ticked(
    form: &mut FindState,
    find: &str,
    edit_in_progress: bool,
    model: &mut Model,
    workbench: &mut WorkbenchSession,
    registry: &PropertyEditorSchema,
) -> Result<(usize, usize), String> {
    form.follow(find);
    let found = find_hits(find, form, model);
    let reader = FieldReader {
        registry,
        locale: workbench.number_locale,
    };
    let edits = prepare_replacements(form, &found, edit_in_progress, model, reader)?;
    let front = model.workspace.content.active_schematic_reference().key();
    let changed = match edits.as_slice() {
        // Values alone in the drawing in front are that drawing's own step.
        [(reference, replacement)]
            if !replacement.changes_names() && reference.key().eq_ignore_ascii_case(&front) =>
        {
            model.replace_text(replacement)?
        }
        // A new name goes to what reads it, and a drawing behind the one in
        // front, or several, change as one step of the project.
        _ => model.replace_text_across_cell_views(&edits)?,
    };
    // The hits left are the ones the reader unticked, and they stay
    // unticked: a second Replace must not change what the first was told
    // to leave alone.
    sync_active_schematic(model, workbench);
    Ok((changed, edits.len()))
}

/// What Replace says once it has replaced, the parts it moved to keep their
/// nets among it.
pub fn replaced_summary(texts: usize, documents: usize, model: &mut Model) -> String {
    let mut said = match documents {
        1 => format!("Replaced {texts} {}.", plural(texts, "hit", "hits")),
        _ => format!("Replaced {texts} hits in {documents} cell views."),
    };
    if let Some(moved) = model.notices.take_remark() {
        said.push_str(&format!(" {moved}"));
    }
    said
}

fn plural<'a>(count: usize, one: &'a str, many: &'a str) -> &'a str {
    if count == 1 { one } else { many }
}

#[cfg(any(test, feature = "test-support"))]
pub mod tests {

    use crate::state::{Component, ComponentType, Point};

    pub fn part(id: u64, name: &str, value: &str) -> Component {
        let mut component =
            Component::new(id, ComponentType::Resistor, Point::new(id as i32 * 100, 0));
        component.name = name.to_owned();
        component.value = value.to_owned();
        component
    }
}
