//! The Models workspace: every part the project can place, found by name or
//! by kind across the project's model files and the RSpice library, each
//! with what it is, where it is written, what uses it and its curves; the
//! model files themselves, in the order a run reads them; and the one
//! model being edited.
//!
//! The navigator lists where parts come from, first to last as a run looks
//! a name up. The stage is one page: a bar with the filter and the type,
//! the parts on the left and the part in hand on the right. Editing a model
//! turns the page to its editor; Parts on the editor's bar, or Escape, turns
//! it back to the parts as they were left, and the model's changes wait on
//! its row until they are saved or let go.

pub(crate) mod card;
pub(crate) use rspice_app_state::workbench::app_state::parts_index as catalog;
mod datasheet;
use rspice_app_workbench::workbench::app::parts_table::keep_library_folders_read;
mod detail;
mod draft;
mod editor;
mod files;
mod folders;
mod in_hand;
mod menu;
mod navigator;
mod parts;
mod ratings;
mod save;
mod update;
mod users;
mod veriloga;

use std::sync::Arc;

use egui::Ui;
use rspice_ui_kit::panels::row_grid;

use crate::ui::widgets::table::TableState;
use crate::workbench::app_state::Model;
use crate::workbench::framework::feature::Cx;
use crate::workbench::framework::requests::{CopyVerilogAModel, ReplaceModel};
use crate::workbench::models::ModelsFeature;

pub use catalog::{Catalog, DeviceClass, SourceKey};
pub(crate) use editor::ask_new;
pub use editor::{ModelEdit, open_new_card};
pub(crate) use folders::{copy_part_in_hand_into_project, place_part_in_hand};
pub use menu::{FILE_MENU, PART_MENU, menu_may_show};
pub(crate) use parts::TABLE_ID as PARTS_FILTER;
pub use save::{EditSave, EditSaveEnd, follow_edit_save, save_edit};
pub(crate) use users::replaceable;

/// The page the part in hand shows under its facts.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, serde::Deserialize, serde::Serialize)]
pub enum DetailTab {
    #[default]
    Curves,
    Parameters,
    Text,
}

/// The part in hand, as a window on another computer finds it in the same
/// project.
#[derive(Debug, Clone, PartialEq, Eq, serde::Deserialize, serde::Serialize)]
pub struct PartOnShow {
    scope: SourceKey,
    key: String,
    tab: DetailTab,
}

/// What the Models workspace keeps between frames.
#[derive(Debug, Clone, Default)]
pub struct ModelsWorkspace {
    /// Where the parts shown come from.
    pub scope: SourceKey,
    /// The part in hand, by its catalog key.
    pub selected: Option<String>,
    /// The type of part shown; `None` shows every type.
    pub class: Option<DeviceClass>,
    /// What is typed in the bar's filter.
    pub filter: String,
    /// The ranges the parts' ratings are kept in.
    pub ratings: ratings::RatingRanges,
    pub table: TableState,
    pub tab: DetailTab,
    pub parameters: TableState,
    /// The one model being edited. It is kept while the parts are in
    /// front, so its changes wait until they are saved or let go.
    pub editing: Option<ModelEdit>,
    /// The save of that model that is under way, while its file is read
    /// again.
    saving: Option<save::EditSaving>,
    /// The page shows the model being edited rather than the parts.
    pub editor_shown: bool,
    /// The model being edited was opened from a part in the design, so the
    /// editor's Back returns there rather than to the parts.
    pub back_to_design: bool,
    /// What the save prompt goes on to once it is answered: asked for while
    /// the model being edited has changes not saved.
    pub switching: Option<Switch>,
    /// The model file the Remove dialog asks about, by its library.
    pub removing: Option<String>,
    /// The part a copy was asked of while the project has a model of its own
    /// by the part's name, by its catalog key: the page asks which to open.
    pub copying: Option<String>,
    /// The New model dialog, while it is up.
    pub creating: Option<files::NewModel>,
    /// The list of every part that uses the part in hand, while it is open.
    users: TableState,
    /// The functional part the Update sheet shows, by its catalog key.
    pub updating: Option<String>,
    /// The parts index as the page last drew it.
    catalog: Option<Arc<Catalog>>,
    /// The copy being edited, while it was never saved, as that index lists
    /// it.
    draft: Option<draft::ListedDraft>,
    /// The parts the table last listed.
    shown: Option<parts::Shown>,
    /// The source of the Verilog-A model in hand.
    source: Option<veriloga::ReadSource>,
    /// The parameters each model file sets, by its library, and the stamp
    /// of the catalogue they were read from.
    file_parameters: Option<(u64, Arc<FileParameters>)>,
}

/// The parameters each of the project's model files sets with `.param`
/// outside its subcircuits, by the library it was read into, each name once.
pub(crate) type FileParameters = std::collections::BTreeMap<String, Vec<String>>;

/// Where the page goes once the model being edited is saved or let go.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Switch {
    /// A part of the catalog, by its key: as a copy in this project when
    /// `copy`, else as its file has it.
    Part { key: String, copy: bool },
    /// A new model, by its name and card type.
    New { name: String, spice_type: String },
    /// The parts: a model written from nothing has no row to wait on.
    Parts,
}

impl ModelsWorkspace {
    /// Turn the page back to the parts. A model with changes keeps them on
    /// its row; one written from nothing and never saved has no row, so
    /// leaving it asks first.
    pub fn show_parts(&mut self) {
        match &self.editing {
            Some(edit) if self.editor_shown && edit.is_from_scratch() && edit.unsaved() => {
                self.switching = Some(Switch::Parts);
            }
            _ => self.editor_shown = false,
        }
    }
}

impl ModelsWorkspace {
    /// The model being edited, while its editor is the page.
    pub(crate) fn edit_in_front(&self) -> Option<&ModelEdit> {
        self.editing.as_ref().filter(|_| self.editor_shown)
    }

    /// The name of the part in hand, and the part itself unless it is in a
    /// library folder, which only this computer has.
    pub fn on_show(&self, model: &Model) -> Option<(String, Option<PartOnShow>)> {
        let key = self.selected.as_deref()?;
        let catalog = (self.catalog.clone()).unwrap_or_else(|| model.parts_index());
        let part = catalog.part(key)?;
        let is_own = part.in_folder.is_some()
            || [&part.source, &self.scope]
                .iter()
                .any(|source| matches!(source, SourceKey::Folder(_)));
        let on_show = (!is_own).then(|| PartOnShow {
            scope: self.scope.clone(),
            key: part.key.clone(),
            tab: self.tab,
        });
        Some((part.name.clone(), on_show))
    }

    /// Take `part` in hand, with nothing filtering it away. False when this
    /// project has no such part.
    pub fn show_part(&mut self, model: &Model, part: &PartOnShow) -> bool {
        if held_catalog(self, model).part(&part.key).is_none() {
            return false;
        }
        unfiltered(self);
        self.scope = part.scope.clone();
        self.selected = Some(part.key.clone());
        self.tab = part.tab;
        true
    }

    /// Take back the last change of the model being edited, or with `undo`
    /// false make the one last taken back again.
    pub(crate) fn step_history(&mut self, undo: bool) {
        match &mut self.editing {
            Some(edit) if undo => edit.undo(),
            Some(edit) => edit.redo(),
            None => {}
        }
    }

    /// Whether the project owns the part in hand, as the catalog last drawn
    /// lists it; none before the workspace has been drawn or while nothing
    /// is chosen.
    pub(crate) fn part_in_hand_owned(&self) -> Option<bool> {
        let catalog = self.catalog.as_ref()?;
        let part = catalog.part(self.selected.as_deref()?)?;
        Some(
            catalog
                .source(&part.source)
                .is_some_and(|source| source.kept == catalog::Kept::Project),
        )
    }
}

/// Edit the part in hand: as a copy in this project when `copy`. A copy of
/// a Verilog-A model is a cell of the project.
pub(crate) fn edit_part_in_hand(cx: &mut Cx<'_, ModelsFeature>, copy: bool) {
    let workspace = &mut cx.state.workspace;
    let Some(catalog) = workspace.catalog.clone() else {
        return;
    };
    let Some(part) = workspace
        .selected
        .as_deref()
        .and_then(|key| catalog.part(key))
    else {
        return;
    };
    // The file of a library folder's part is copied into the project first.
    if part.in_folder.is_some() || part.text_refusal().is_some() {
        return;
    }
    match part.built_in_veriloga() {
        Some(model) if copy => cx.wb.outbox.push(CopyVerilogAModel {
            registry_name: model.registry_name,
        }),
        Some(_) => {}
        None if copy => {
            editor::copy_part(workspace, &catalog, &cx.model.model_library_manager, part);
        }
        None => editor::open_part(
            workspace,
            &catalog,
            &cx.model.model_library_manager,
            part,
            false,
        ),
    }
}

/// Show the part `model` of the model file `library` in hand, among the
/// file's parts with nothing filtering it away: for one size bin of a
/// family, the family.
pub(crate) fn reveal(workspace: &mut ModelsWorkspace, model: &Model, library: &str, name: &str) {
    let catalog = held_catalog(workspace, model);
    workspace.scope = SourceKey::File(library.to_owned());
    unfiltered(workspace);
    workspace.selected = Some(
        catalog
            .part_named(library, name)
            .map_or_else(|| format!("{library}\u{1f}{name}"), |part| part.key.clone()),
    );
    workspace.editor_shown = false;
    workspace.back_to_design = false;
}

/// Show `name`, a name the design gives that no model file defines, in
/// hand under Used in this design, with nothing filtering it away.
pub(crate) fn reveal_undefined(workspace: &mut ModelsWorkspace, model: &Model, name: &str) {
    let catalog = held_catalog(workspace, model);
    workspace.scope = SourceKey::UsedInDesign;
    unfiltered(workspace);
    workspace.selected = catalog
        .undefined
        .iter()
        .find(|part| part.name.eq_ignore_ascii_case(name))
        .map(|part| part.key.clone());
    workspace.editor_shown = false;
    workspace.back_to_design = false;
}

/// Nothing typed in the filter, every type shown and no range set.
fn unfiltered(workspace: &mut ModelsWorkspace) {
    workspace.filter.clear();
    workspace.class = None;
    workspace.ratings = Default::default();
}

/// Edit the part `name` of the model file `library`, as a part in the design
/// asks, with the editor's Back returning to the design. False when no file
/// of the project holds it.
pub(crate) fn edit_from_design(
    workspace: &mut ModelsWorkspace,
    model: &Model,
    library: &str,
    name: &str,
) -> bool {
    let catalog = held_catalog(workspace, model);
    let Some(part) = catalog.part_named(library, name) else {
        return false;
    };
    workspace.scope = SourceKey::File(library.to_owned());
    unfiltered(workspace);
    workspace.selected = Some(part.key.clone());
    editor::open_part(
        workspace,
        &catalog,
        &model.model_library_manager,
        part,
        false,
    );
    workspace.back_to_design = true;
    true
}

/// Keep the model being edited, while it has changes not saved, where the
/// project's autosave reads it: a crash loses none of it. A model edit a
/// recovered autosave brought back is opened first, as it was left.
pub(crate) fn keep_unsaved_model_edit(workspace: &mut ModelsWorkspace, model: &mut Model) {
    if let Some(recovered) = model.recovered_model_edit.take() {
        let catalog = held_catalog(workspace, model);
        editor::recover(workspace, &catalog, recovered);
    }
    editor::keep_unsaved(workspace.editing.as_ref(), &mut model.unsaved_model_edit);
}

/// Open Choose model… over every part that uses the part in hand, read as
/// the design stands.
pub(crate) fn replace_model_in_hand(cx: &mut Cx<'_, ModelsFeature>) {
    let _ = catalog_of(cx);
    let Some(part) = cx.state.workspace.part_in_hand() else {
        return;
    };
    if matches!(replaceable(cx.model, &part.used_by), Some(Ok(()))) {
        cx.wb.outbox.push(ReplaceModel {
            users: part.used_by.clone(),
        });
    }
}

/// The parameters each of `model`'s model files sets, read again from the
/// files' text only when the catalogue changed: never on a frame.
fn parameters_of(workspace: &mut ModelsWorkspace, model: &Model) -> Arc<FileParameters> {
    let stamp = model.model_library_manager.content_stamp();
    if let Some((read_at, parameters)) = &workspace.file_parameters
        && *read_at == stamp
    {
        return Arc::clone(parameters);
    }
    let parameters = Arc::new(
        model
            .model_library_manager
            .lookup_order()
            .into_iter()
            .map(|library| {
                let mut seen = std::collections::BTreeSet::new();
                let names = library
                    .source_contents
                    .iter()
                    .filter(|content| {
                        !rspice_model_library::file_contents::is_veriloga(&content.path)
                    })
                    .flat_map(|content| {
                        rspice_core::library::parameter_names(&content.path, content.text())
                    })
                    .filter(|name| seen.insert(name.to_ascii_lowercase()))
                    .collect();
                (library.name.clone(), names)
            })
            .collect(),
    );
    workspace.file_parameters = Some((stamp, Arc::clone(&parameters)));
    parameters
}

/// The catalog as the project stands, read again only when it changed.
fn catalog_of(cx: &mut Cx<'_, ModelsFeature>) -> Arc<Catalog> {
    held_catalog(&mut cx.state.workspace, cx.model)
}

/// The parts index of `model`, with the copy being edited in it while it was
/// never saved, which `workspace` keeps as the page last drew it.
fn held_catalog(workspace: &mut ModelsWorkspace, model: &Model) -> Arc<Catalog> {
    let catalog = draft::listed(workspace, &model.model_library_manager, model.parts_index());
    workspace.catalog = Some(Arc::clone(&catalog));
    catalog
}

/// Look at what the project's model files hold on disk when the page
/// opens, and again when the project or its catalogue moves: on events,
/// never on a frame. The frame the page last drew on, which tells an opening
/// from the next frame, is kept in the context: it is nothing a reader sees.
fn look_at_model_files(ctx: &egui::Context, model: &mut Model) {
    let frame = ctx.cumulative_frame_nr();
    let drawn = egui::Id::new(("workbench.models", "drawn on"));
    let opened = ctx.data_mut(|data| {
        let last = data.get_temp::<u64>(drawn);
        data.insert_temp(drawn, frame);
        last.is_none_or(|last| last + 1 < frame)
    });
    model.keep_model_files_looked_at(opened);
}

/// How tall the page's top bars stand: the dock headers beside them do, so
/// the three end on one line. Every header row under it, in each column of
/// the page and in the navigator, is one row of the [`row_grid`] tall.
fn top_bar_height(ui: &Ui) -> f32 {
    let viewport = ui.ctx().content_rect().size();
    crate::workbench::layout::document_bar_height(viewport.x, viewport.y)
}

/// The workspace's stage: the model being edited, or the parts.
pub(crate) fn show(ui: &mut Ui, cx: &mut Cx<'_, ModelsFeature>) {
    look_at_model_files(ui.ctx(), cx.model);
    // The curves start with the minor grid as a new Results waveform view
    // does.
    cx.state.model_curves.minor_grid = cx
        .model
        .preferences
        .toggle(rspice_app_state::workbench::preferences::TogglePreference::WaveMinorGrid);
    keep_library_folders_read(ui.ctx(), cx.model, "workbench.models");
    let catalog = catalog_of(cx);
    let workspace = &mut cx.state.workspace;
    workspace.editor_shown &= workspace.editing.is_some();
    workspace.back_to_design &= workspace.editor_shown || workspace.switching.is_some();
    let editing = workspace.editor_shown;
    row_grid(ui, |ui| {
        if editing {
            editor::show(ui, cx, &catalog);
        } else {
            parts::show(ui, cx, &catalog);
        }
    });
    files::show_dialogs(ui.ctx(), cx, &catalog);
    datasheet::show_dialog(ui.ctx(), cx);
    update::show(ui.ctx(), cx, &catalog);
}

/// The workspace's navigator: where parts come from.
pub(crate) fn show_navigator(ui: &mut Ui, cx: &mut Cx<'_, ModelsFeature>) {
    let catalog = catalog_of(cx);
    let row = row_grid(ui, |ui| {
        navigator::show(ui, &mut cx.state.workspace, &catalog, cx.model)
    });
    if let Some(row) = row {
        menu::file_menu(cx, &row);
    }
}
