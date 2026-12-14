//! The Verilog-A source navigator.
//!
//! It shows one file at a time out of a project-owned bundle, so the rail's
//! first job is choosing which. Before this existed the selection had no UI
//! writer at all: a bundle's included files and build profile were authored
//! and then unreachable, because only the bundle root was ever opened.
//!
//! Rows state the role the bundle records, never a guess from the filename,
//! and only a role other than ordinary source: a label every row wears tells
//! the reader nothing.
//!
//! Every operation on a file is its row's: its menu holds them all, and F2
//! and Delete do the two a list's keys always do. Below the files, the
//! Verilog-A rail states what the file in front of the reader includes and
//! where each include resolved, which files include it, what it declares,
//! and where the cell is placed.

use super::rail;
use super::*;
use egui::{Response, ScrollArea, Ui, Vec2};

use crate::ui::panels::{WorkbenchIcon, section_header};
use crate::ui::theme::{self, FontWeight};
use crate::ui::tokens::{self, Tokens};

use crate::state::{ProjectSourceBundle, ProjectSourceId};
use crate::workbench::app::dialogs::source_document::leaf_name;
use crate::workbench::app_state::PlatformState;
use crate::workbench::app_state::cell_usage::CellInstanceUse;
use crate::workbench::design_system::{PANEL_SECTION_H, Problem, elide_text, paint_problem_mark};
use crate::workbench::documents::source_editing::{
    self, SourceEditingState, SourceIncludeTarget, SourceNavigation, SourceOutlineGroup,
    VerilogAHeaderView, document_navigation,
};
use crate::workbench::{MessageCatalog, MessageId};
use rspice_app_state::workbench::app_state::model::Model;

/// What a source bundle rail reads, and writes in place: the model, the
/// Verilog-A editor's state, the platform's and the message catalogue.
pub(crate) struct SourceRail<'a> {
    pub(crate) model: &'a Model,
    pub(crate) source_editing: &'a mut SourceEditingState,
    pub(crate) platform: &'a PlatformState,
    pub(crate) messages: MessageCatalog,
}

/// What a rail asked of the whole application once it had drawn.
#[derive(Debug)]
pub(crate) enum RailAction {
    /// Open the New file form over the file at `path`.
    NewFile {
        bundle_id: ProjectSourceId,
        path: String,
    },
    /// Open the schematic an instance of the cell is placed in.
    OpenInstance(CellInstanceUse),
}

/// The rail of a Verilog-A cell view's bundle, with its file operations.
pub(super) fn veriloga(ui: &mut Ui, parts: &mut SourceRail<'_>) -> Option<RailAction> {
    let reference = parts.model.workspace.content.active_view.clone();
    let messages = parts.messages;
    let actions = active_bundle(parts.model).map(|bundle| FileActions {
        bundle_id: bundle.id(),
        held: source_editing::source_file_mutation_block_reason_in(
            parts.model,
            parts.source_editing,
            parts.platform,
            messages,
        )
        .or_else(|| {
            parts
                .model
                .active_view_read_only()
                .then(|| messages.text(MessageId::SourceReadOnlyDocumentDetail))
        }),
    });
    let rail = Rail {
        id_salt: "workbench.veriloga.navigator",
        // One list: the build profile is a file of the bundle like any
        // other, and its row says what it is.
        files_title: MessageId::SourceNavigatorFiles,
        files: bundle_rows(parts.model),
        active: active_path(parts.model, parts.source_editing),
        actions,
        used_in: Some(
            parts
                .model
                .cell_instances(&reference.library, &reference.cell, None),
        ),
    };
    show_rail(ui, parts, rail)
}

/// Everything one rail lists, gathered before it paints.
struct Rail {
    id_salt: &'static str,
    files_title: MessageId,
    files: Vec<BundleRow>,
    active: Option<String>,
    actions: Option<FileActions>,
    /// The cell's placed instances, for a rail whose bundle is a cell view's.
    used_in: Option<Vec<CellInstanceUse>>,
}

/// New file, offered by the rail that lists the files: in its header, and in
/// every file row's menu, which includes the new file from that row's file.
struct FileActions {
    bundle_id: ProjectSourceId,
    /// Why no file can change now, when none can: what holds every file
    /// operation, or a cell that is read-only.
    held: Option<String>,
}

/// The height at which the controls are sized for a finger.
const TOUCH_CONTROL_HEIGHT: f32 = 44.0;

/// The side of a rail's icon: the height of the header it sits in with a
/// mouse, and as large as every other control where a finger is the pointer.
fn file_action_side(ctx: &egui::Context) -> f32 {
    let control = Tokens::get(ctx).metrics.ctl_h;
    if control >= TOUCH_CONTROL_HEIGHT {
        control
    } else {
        PANEL_SECTION_H
    }
}

/// New file as an icon at the right of a section header that spans
/// `header`, its new file included from the file in front of the reader.
fn header_file_actions(
    ui: &mut Ui,
    header: egui::Rect,
    actions: &FileActions,
    active: &str,
    messages: MessageCatalog,
) -> Option<RailRequest> {
    let side = file_action_side(ui.ctx());
    let mut strip = ui.new_child(
        egui::UiBuilder::new()
            .max_rect(header.shrink2(Vec2::new(6.0, 0.0)))
            .layout(egui::Layout::right_to_left(egui::Align::Center)),
    );
    let label = messages.text(MessageId::SourceNewFile);
    let response = strip
        .add_enabled_ui(actions.held.is_none(), |ui| {
            crate::workbench::design_system::icon_button(
                ui,
                WorkbenchIcon::Add,
                &label,
                false,
                Vec2::splat(side),
            )
        })
        .inner;
    let response = match &actions.held {
        Some(reason) => response.on_disabled_hover_text(reason),
        None => response,
    };
    response
        .clicked()
        .then(|| RailRequest::NewFile(active.to_owned()))
}

/// A file row's menu: New file, included from the row's file. Held, with
/// its hover saying why, while no file can change.
fn row_file_menu(
    response: &Response,
    actions: &FileActions,
    path: &str,
    messages: MessageCatalog,
) -> Option<RailRequest> {
    let mut requested = None;
    let (popup, _) = row_context_menu(response);
    popup.show(|ui| {
        let item = ui.add_enabled(
            actions.held.is_none(),
            egui::Button::new(messages.text(MessageId::SourceNewFile)),
        );
        let item = match &actions.held {
            Some(reason) => item.on_disabled_hover_text(reason),
            None => item,
        };
        if item.clicked() {
            requested = Some(RailRequest::NewFile(path.to_owned()));
            ui.close();
        }
    });
    requested
}

/// One selectable file in a project-owned source bundle.
struct BundleRow {
    logical_path: String,
    label: String,
}

/// The bundle's source files. Its build profile is Build settings' to edit,
/// so it is no row of its own.
fn bundle_rows(model: &Model) -> Vec<BundleRow> {
    let Some(bundle) = active_bundle(model) else {
        return Vec::new();
    };
    let root = bundle.root();
    std::iter::once(root.logical_path())
        .chain(bundle.files().iter().map(|file| file.logical_path()))
        .filter(|logical_path| !bundle.is_build_profile(logical_path))
        .map(|logical_path| BundleRow {
            label: leaf_name(logical_path),
            logical_path: logical_path.to_owned(),
        })
        .collect()
}

/// The bundle this rail lists: the one every editor host and command resolves,
/// so the rail can never offer the files of a bundle the editor is not showing.
fn active_bundle(model: &Model) -> Option<&crate::state::ProjectSourceBundle> {
    model.workspace.active_source_bundle()
}

fn active_path(model: &Model, code: &SourceEditingState) -> Option<String> {
    source_editing::active_bundle_path(&model.workspace, code)
}

fn select(model: &Model, code: &mut SourceEditingState, logical_path: &str) {
    source_editing::select_source_document(&model.workspace, code, logical_path);
}

/// What a click in the rail asked for, applied once the rows are painted.
enum RailRequest {
    Select(String),
    /// Open the New file form over the file at the path.
    NewFile(String),
    /// Edit `path` with its caret on `line`.
    Reveal {
        path: String,
        line: usize,
    },
    /// Read a built-in header in the editor well.
    ViewHeader(&'static str),
    OpenInstance(CellInstanceUse),
}

fn show_rail(ui: &mut Ui, parts: &mut SourceRail<'_>, rail: Rail) -> Option<RailAction> {
    let messages = parts.messages;
    let bundle = parts.model.workspace.active_source_bundle();
    let bundle_id = bundle.map(crate::state::ProjectSourceBundle::id);
    let navigation = match (rail.active.as_deref(), bundle) {
        (Some(path), Some(bundle)) => document_navigation(
            parts.source_editing.veriloga.reading.as_ref(),
            bundle,
            &mut parts.source_editing.source_index_cache,
            path,
        ),
        _ => SourceNavigation::default(),
    };
    let importers = match (rail.active.as_deref(), bundle) {
        (Some(path), Some(bundle)) => importers(bundle, path),
        _ => Vec::new(),
    };
    let header = bundle_id
        .zip(rail.active.as_deref())
        .and_then(|(bundle_id, path)| {
            source_editing::viewed_veriloga_header(&parts.source_editing.veriloga, bundle_id, path)
        })
        .map(|(identity, _)| identity);
    let mut request = None;

    rail::open(ui.ctx());
    ScrollArea::vertical()
        .id_salt(rail.id_salt)
        .auto_shrink([false, false])
        .show(ui, |ui| {
            ui.set_width(ui.available_width());
            'rows: {
                if rail.files.is_empty() {
                    muted(ui, &messages.text(MessageId::SourceNavigatorNoBundle));
                    break 'rows;
                }
                files_section(ui, &rail, header, messages, &mut request);
                if rail.active.is_none() {
                    break 'rows;
                }
                clear_last_row(ui, true);
                includes_section(ui, &navigation, &importers, header, messages, &mut request);
                clear_last_row(ui, !navigation.includes.is_empty() || !importers.is_empty());
                outline_section(ui, &navigation, messages, &mut request);
                if let Some(used_in) = &rail.used_in {
                    clear_last_row(ui, !navigation.outline.is_empty());
                    used_in_section(ui, used_in, messages, &mut request);
                }
            }
            // Inside the area and below the last row: the keys need the whole
            // rail, and the row they land on is scrolled to by this area.
            let _ = rail::traverse(ui, false);
        });

    match request {
        None => {}
        Some(RailRequest::Select(path)) => {
            select(parts.model, parts.source_editing, &path);
        }
        Some(RailRequest::NewFile(path)) => {
            if let Some(file_actions) = rail.actions.as_ref() {
                return Some(RailAction::NewFile {
                    bundle_id: file_actions.bundle_id,
                    path,
                });
            }
        }
        Some(RailRequest::Reveal { path, line }) => {
            select(parts.model, parts.source_editing, &path);
            if let Some(bundle_id) = bundle_id {
                // The shared code editor consumes this on its next frame,
                // which is the frame it shows `path` in.
                crate::workbench::text_editor::text_editor_commands::queue_reveal_line(
                    ui.ctx(),
                    source_editing::source_editor_id(bundle_id, &path),
                    line,
                );
            }
        }
        Some(RailRequest::ViewHeader(identity)) => {
            if let (Some(bundle_id), Some(over)) = (bundle_id, rail.active) {
                parts.source_editing.veriloga.viewed_header = Some(VerilogAHeaderView {
                    bundle_id,
                    over,
                    identity,
                });
            }
        }
        Some(RailRequest::OpenInstance(usage)) => return Some(RailAction::OpenInstance(usage)),
    }
    None
}

/// The bundle's files, with the file operations in the section's header: the
/// files are what they create, rename and delete.
fn files_section(
    ui: &mut Ui,
    rail: &Rail,
    header: Option<&'static str>,
    messages: MessageCatalog,
    request: &mut Option<RailRequest>,
) {
    let top = ui.cursor().top();
    // An icon sized for a finger is taller than the header, so the difference
    // goes either side of the title and the two stay level.
    let has_icons = rail.actions.is_some() && rail.active.is_some();
    let lead = if has_icons {
        ((file_action_side(ui.ctx()) - PANEL_SECTION_H) * 0.5).max(0.0)
    } else {
        0.0
    };
    ui.add_space(lead);
    section_header(
        ui,
        &messages.text(rail.files_title),
        rail.actions
            .is_none()
            .then(|| rail.files.len().to_string())
            .as_deref(),
    );
    ui.add_space(lead);
    if let (Some(file_actions), Some(path)) = (rail.actions.as_ref(), rail.active.as_deref()) {
        let band = egui::Rect::from_x_y_ranges(ui.max_rect().x_range(), top..=ui.cursor().top());
        if let Some(action) = header_file_actions(ui, band, file_actions, path, messages) {
            *request = Some(action);
        }
    }
    for row in &rail.files {
        // A header open in the editor is what the reader is looking at; no
        // file row claims the editor then.
        let is_active =
            header.is_none() && rail.active.as_deref() == Some(row.logical_path.as_str());
        let response = design_row(ui, WorkbenchIcon::Code, &row.label, is_active, None);
        if response.clicked() {
            *request = Some(RailRequest::Select(row.logical_path.clone()));
        }
        if let Some(file_actions) = rail.actions.as_ref()
            && let Some(chosen) =
                row_file_menu(&response, file_actions, &row.logical_path, messages)
        {
            *request = Some(chosen);
        }
    }
}

/// The files of `bundle` that include `logical_path`, as the bundle records
/// them: persisted dependency records, never a re-parse of the text, so the
/// rail cannot claim an edge the project does not hold.
fn importers(bundle: &ProjectSourceBundle, logical_path: &str) -> Vec<String> {
    let mut importers: Vec<String> = bundle
        .dependencies()
        .iter()
        .filter(|dependency| {
            crate::state::project_source_paths_equal(dependency.imported(), logical_path)
        })
        .map(|dependency| dependency.importer().to_owned())
        .collect();
    importers.sort();
    importers.dedup();
    importers
}

/// Every include the file pulls in and where it resolved, then the files
/// that include it. A project file opens for editing, a built-in header
/// opens read-only in the same well, and a name nothing holds is marked and
/// takes the reader to its directive. The header counts the files included;
/// the files that include this one are listed under their own caption.
fn includes_section(
    ui: &mut Ui,
    navigation: &SourceNavigation,
    importers: &[String],
    header: Option<&'static str>,
    messages: MessageCatalog,
    request: &mut Option<RailRequest>,
) {
    section_header(
        ui,
        &messages.text(MessageId::SourceNavigatorIncludes),
        Some(&navigation.includes.len().to_string()),
    );
    for include in &navigation.includes {
        match &include.target {
            SourceIncludeTarget::Project(path) => {
                let response = design_row(ui, WorkbenchIcon::Code, &leaf_name(path), false, None)
                    .on_hover_text(path);
                if response.clicked() {
                    *request = Some(RailRequest::Select(path.clone()));
                }
            }
            SourceIncludeTarget::BuiltIn(identity) => {
                let response = design_row(
                    ui,
                    WorkbenchIcon::Code,
                    &leaf_name(identity),
                    header == Some(*identity),
                    Some(&messages.text(MessageId::SourceNavigatorIncludeBuiltIn)),
                )
                .on_hover_text(*identity);
                if response.clicked() {
                    *request = Some(RailRequest::ViewHeader(identity));
                }
            }
            SourceIncludeTarget::Missing { including, line } => {
                let response = design_row(ui, WorkbenchIcon::Code, &include.requested, false, None);
                // The mark carries the severity at the row's trailing edge,
                // where the other rows state where their include resolved;
                // the name beside it stays neutral.
                let rect = response.rect;
                paint_problem_mark(
                    ui.painter(),
                    egui::Rect::from_center_size(
                        egui::pos2(rect.right() - rect.height() * 0.5, rect.center().y),
                        Vec2::splat(rect.height() * 0.4),
                    ),
                    Problem::Failure,
                );
                let announced = Problem::Failure.announce(&include.requested);
                response.widget_info(|| {
                    egui::WidgetInfo::labeled(
                        egui::WidgetType::SelectableLabel,
                        ui.is_enabled(),
                        &announced,
                    )
                });
                let response = response
                    .on_hover_text(messages.text(MessageId::SourceNavigatorIncludeNotFound));
                if response.clicked() {
                    *request = Some(RailRequest::Reveal {
                        path: including.clone(),
                        line: *line,
                    });
                }
            }
        }
    }
    if importers.is_empty() {
        return;
    }
    group_caption(ui, &messages.text(MessageId::SourceNavigatorIncludedBy));
    for importer in importers {
        let response = design_row(ui, WorkbenchIcon::Code, &leaf_name(importer), false, None)
            .on_hover_text(importer);
        if response.clicked() {
            *request = Some(RailRequest::Select(importer.clone()));
        }
    }
}

/// What the file declares, a row per name, grouped by kind under a caption.
fn outline_section(
    ui: &mut Ui,
    navigation: &SourceNavigation,
    messages: MessageCatalog,
    request: &mut Option<RailRequest>,
) {
    section_header(
        ui,
        &messages.text(MessageId::SourceNavigatorOutline),
        Some(&navigation.outline.len().to_string()),
    );
    let mut group = None;
    for row in &navigation.outline {
        if group != Some(row.group) {
            group_caption(ui, &messages.text(outline_group_title(row.group)));
            group = Some(row.group);
        }
        let clicked = {
            // The name is the row's identity and reads whole; the detail
            // takes what is left beside it and elides. A quarter of the
            // row is the icon column and the gaps around the detail.
            let name_width = ui
                .painter()
                .layout_no_wrap(
                    row.name.clone(),
                    theme::sans(SCHEMATIC_NAV_LABEL_SIZE, FontWeight::Regular),
                    egui::Color32::PLACEHOLDER,
                )
                .size()
                .x;
            let detail = elide_text(
                ui,
                &row.detail,
                &theme::mono(SCHEMATIC_NAV_META_SIZE, FontWeight::Regular),
                ui.available_width() * 0.75 - name_width,
            );
            let response = design_row(
                ui,
                outline_group_icon(row.group),
                &row.name,
                false,
                (!detail.is_empty()).then_some(detail.as_str()),
            );
            let response = if detail == row.detail {
                response
            } else {
                response.on_hover_text(&row.detail)
            };
            response.clicked()
        };
        if clicked {
            *request = Some(RailRequest::Reveal {
                path: row.path.clone(),
                line: row.line,
            });
        }
    }
}

/// One row of the rail, on the Design navigator's pitch, label and meta
/// sizes and inset, so the pane reads the same over a module as over a
/// schematic.
fn design_row(
    ui: &mut Ui,
    icon: WorkbenchIcon,
    label: &str,
    selected: bool,
    meta: Option<&str>,
) -> Response {
    schematic_nav_row_indented_response(ui, icon, label, selected, meta, 0, false, false, false)
}

/// A group's caption in the faint caption tone, on a row shorter than the
/// rows it heads: on a whole row it stood as far from its own rows as from the
/// group above, and the gap above it read as a hole in the list.
fn group_caption(ui: &mut Ui, text: &str) {
    let t = Tokens::get(ui.ctx());
    let (rect, response) = ui.allocate_exact_size(
        Vec2::new(ui.available_width().max(1.0), GROUP_CAPTION_HEIGHT),
        egui::Sense::hover(),
    );
    ui.painter().text(
        egui::pos2(rect.left() + GROUP_CAPTION_LEFT, rect.center().y),
        egui::Align2::LEFT_CENTER,
        text,
        theme::sans(tokens::FS_0, FontWeight::Regular),
        t.color.text_faint,
    );
    response
        .widget_info(|| egui::WidgetInfo::labeled(egui::WidgetType::Label, ui.is_enabled(), text));
}

/// Where a group caption's text starts: the inset a navigator's message row
/// keeps, left of the rows' icon column, so a caption heads its group.
const GROUP_CAPTION_LEFT: f32 = 10.0;

/// A group caption's height: four points short of a row.
const GROUP_CAPTION_HEIGHT: f32 = 20.0;

/// The space under a section's last row, so the row clears the next section's
/// header by about as much as a header clears the row under it. A row's own
/// padding alone left its text nearly touching the header below.
const SECTION_END_GAP: f32 = 4.0;

/// Leave [`SECTION_END_GAP`] under a section that drew rows; a section with
/// none is its header alone, which the next header follows directly.
fn clear_last_row(ui: &mut Ui, drew_rows: bool) {
    if drew_rows {
        ui.add_space(SECTION_END_GAP);
    }
}

const fn outline_group_title(group: SourceOutlineGroup) -> MessageId {
    match group {
        SourceOutlineGroup::Module => MessageId::SourceNavigatorOutlineModule,
        SourceOutlineGroup::Ports => MessageId::SourceNavigatorOutlinePorts,
        SourceOutlineGroup::Parameters => MessageId::SourceNavigatorOutlineParameters,
        SourceOutlineGroup::Variables => MessageId::SourceNavigatorOutlineVariables,
        SourceOutlineGroup::Nets => MessageId::SourceNavigatorOutlineNets,
        SourceOutlineGroup::Functions => MessageId::SourceNavigatorOutlineFunctions,
    }
}

/// A kind's own glyph where the icon set has one that fits. Variables and
/// functions have none, and share the code mark; their caption names them.
const fn outline_group_icon(group: SourceOutlineGroup) -> WorkbenchIcon {
    match group {
        SourceOutlineGroup::Module => WorkbenchIcon::VerilogA,
        SourceOutlineGroup::Ports => WorkbenchIcon::Pin,
        SourceOutlineGroup::Parameters => WorkbenchIcon::Sliders,
        SourceOutlineGroup::Nets => WorkbenchIcon::Wire,
        SourceOutlineGroup::Variables | SourceOutlineGroup::Functions => WorkbenchIcon::Code,
    }
}

/// The cell's instances across the project's schematics. Its header counts
/// them, which is the whole answer when there are none.
fn used_in_section(
    ui: &mut Ui,
    used_in: &[CellInstanceUse],
    messages: MessageCatalog,
    request: &mut Option<RailRequest>,
) {
    section_header(
        ui,
        &messages.text(MessageId::SourceNavigatorUsedIn),
        Some(&used_in.len().to_string()),
    );
    for usage in used_in {
        let response = design_row(
            ui,
            WorkbenchIcon::Instance,
            &format!("{} / {}", usage.schematic.cell, usage.instance),
            false,
            None,
        )
        .on_hover_text(usage.schematic.display_path());
        if response.clicked() {
            *request = Some(RailRequest::OpenInstance(usage.clone()));
        }
    }
}

#[cfg(test)]
mod tests;
