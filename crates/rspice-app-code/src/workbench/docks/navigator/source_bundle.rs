//! The Verilog-A source navigator.
//!
//! Its Files section lists the source's files as its includes reach them:
//! the main file first, and each file, standard header or missing name
//! under the file whose `` `include `` reaches it, with the line of that
//! include. Choosing a file shows it in the editor, a standard header is
//! read in the same well, and a missing name takes the reader to the
//! include that asks for it. Below the files, the rail lists what the file
//! in front declares and where the cell is placed.

use super::rail;
use super::*;
use egui::{Response, ScrollArea, Ui, Vec2};
use rspice_ui_kit::arranged::Noted as _;

use crate::ui::panels::{WorkbenchIcon, section_header};
use crate::ui::theme::{self, FontWeight};
use crate::ui::tokens::{self, Tokens};

use crate::state::{ProjectSourceBundle, ProjectSourceId};
use crate::workbench::app::dialogs::source_document::leaf_name;
use crate::workbench::app_state::PlatformState;
use crate::workbench::app_state::cell_usage::CellInstanceUse;
use crate::workbench::design_system::{PANEL_SECTION_H, elide_text};
use crate::workbench::documents::source_editing::{
    self, SourceEditingState, SourceNavigation, SourceOutlineGroup, VerilogAHeaderView,
    document_navigation,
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
    /// Open the New file form over the file at `path`, to make a file
    /// beside the main file that `path` includes.
    NewFile {
        bundle_id: ProjectSourceId,
        path: String,
    },
    /// Show `folder` in the computer's file manager.
    ShowInFolder(std::path::PathBuf),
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
        files_title: MessageId::SourceNavigatorFiles,
        files: active_bundle(parts.model).map_or_else(Vec::new, |bundle| {
            let read = parts
                .source_editing
                .veriloga
                .reading
                .as_ref()
                .filter(|reading| reading.bundle().id() == bundle.id())
                .map(|reading| reading.reading());
            file_rows(
                bundle,
                read,
                parts.model.workspace.content.project.data_root(),
                messages,
            )
        }),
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
    files: Vec<FileRow>,
    active: Option<String>,
    actions: Option<FileActions>,
    /// The cell's placed instances, for a rail whose bundle is a cell view's.
    used_in: Option<Vec<CellInstanceUse>>,
}

/// New include file, offered in the header of the section that lists the
/// files.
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

/// New include file as an icon at the right of a section header that spans
/// `header`, its `` `include `` written into the file in front of the reader.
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
    let label = messages.text(MessageId::SourceNewIncludeFile);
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

/// A file row's menu: Open, Show in folder for a file on this computer,
/// and Copy path. A standard header has no folder to reveal.
fn file_row_menu(
    response: &Response,
    row: &FileRow,
    messages: MessageCatalog,
) -> Option<RailRequest> {
    let mut requested = None;
    let (popup, _) = row_context_menu(response);
    popup.show(|ui| {
        if ui
            .button(messages.text(MessageId::SourceFileOpen))
            .clicked()
        {
            requested = row.open();
            ui.close();
        }
        if let Some(folder) = &row.folder
            && ui
                .button(messages.text(MessageId::SourceFileShowInFolder))
                .clicked()
        {
            requested = Some(RailRequest::ShowInFolder(folder.clone()));
            ui.close();
        }
        if ui
            .button(messages.text(MessageId::SourceFileCopyPath))
            .clicked()
        {
            requested = Some(RailRequest::CopyPath(row.path.clone()));
            ui.close();
        }
    });
    requested
}

/// One row of the Files section: the main file, a file an include reaches,
/// a standard header, or a name nothing holds.
struct FileRow {
    /// How many includes deep it is: the main file is 0.
    depth: usize,
    target: FileTarget,
    /// The file's name, a header's, or the name a missing include asks for.
    name: String,
    /// What the row states at its right: the include's line, `built-in`
    /// or `not found`.
    meta: Option<String>,
    /// The file's whole path, a header's identity, or where a missing
    /// include was looked for: what the row says under the pointer.
    hover: String,
    /// What Copy path copies.
    path: String,
    /// The include that reached it: the file that writes it, and its line.
    include: Option<(String, usize)>,
    /// The folder holding the file on this computer.
    folder: Option<std::path::PathBuf>,
}

/// What a Files row stands for.
enum FileTarget {
    /// A file of the source, by its logical path.
    File(String),
    /// A standard header built into RSpice, by its identity.
    BuiltIn(&'static str),
    /// A name nothing holds.
    Missing,
}

impl FileRow {
    /// What choosing the row asks for: the file in the editor, the header
    /// in the same well, or the include that asks for a missing name.
    fn open(&self) -> Option<RailRequest> {
        match &self.target {
            FileTarget::File(path) => Some(RailRequest::Select(path.clone())),
            FileTarget::BuiltIn(identity) => Some(RailRequest::ViewHeader(identity)),
            FileTarget::Missing => self
                .include
                .as_ref()
                .map(|(path, line)| RailRequest::Reveal {
                    path: path.clone(),
                    line: *line,
                }),
        }
    }
}

/// What the rows of one source are read with.
struct RowSource<'a> {
    bundle: &'a ProjectSourceBundle,
    project_folder: Option<&'a std::path::Path>,
    messages: MessageCatalog,
}

impl RowSource<'_> {
    fn file(&self, path: &str, depth: usize, include: Option<(String, usize)>) -> FileRow {
        let disk = self.bundle.disk_path(path);
        let whole = disk
            .as_ref()
            .map_or_else(|| path.to_owned(), |disk| disk.display().to_string());
        FileRow {
            depth,
            target: FileTarget::File(path.to_owned()),
            name: leaf_name(path),
            meta: include.as_ref().map(|(_, line)| {
                self.messages.format(
                    MessageId::SourceNavigatorIncludeLine,
                    &[("line", &line.to_string())],
                )
            }),
            hover: whole.clone(),
            path: whole,
            include,
            folder: if cfg!(target_arch = "wasm32") {
                None
            } else {
                disk.and_then(|disk| disk.parent().map(std::path::Path::to_path_buf))
            },
        }
    }

    fn built_in(&self, identity: &'static str, depth: usize, include: (String, usize)) -> FileRow {
        FileRow {
            depth,
            target: FileTarget::BuiltIn(identity),
            name: leaf_name(identity),
            meta: Some(self.messages.text(MessageId::SourceNavigatorIncludeBuiltIn)),
            hover: identity.to_owned(),
            path: identity.to_owned(),
            include: Some(include),
            folder: None,
        }
    }

    fn missing(&self, requested: &str, depth: usize, including: &str, line: usize) -> FileRow {
        let places = self.looked_in(including, requested);
        FileRow {
            depth,
            target: FileTarget::Missing,
            name: requested.to_owned(),
            meta: Some(self.messages.text(MessageId::SourceNavigatorIncludeMissing)),
            hover: self.messages.format(
                MessageId::SourceNavigatorIncludeLookedFor,
                &[("name", requested), ("places", &places.join("\n"))],
            ),
            path: requested.to_owned(),
            include: Some((including.to_owned(), line)),
            folder: None,
        }
    }

    /// Where an include of `requested` written in `including` was looked
    /// for, before the standard headers: beside the file that writes it,
    /// then in each include folder of Build settings.
    fn looked_in(&self, including: &str, requested: &str) -> Vec<String> {
        #[cfg(not(target_arch = "wasm32"))]
        if let (Some(root), Some(disk)) = (
            self.bundle.file_path(self.project_folder),
            self.bundle.disk_path(including),
        ) {
            return disk
                .parent()
                .map(|folder| folder.join(requested))
                .into_iter()
                .chain(
                    crate::state::workspace::disk_include_folders(self.bundle, &root)
                        .into_iter()
                        .map(|folder| folder.join(requested)),
                )
                .map(|path| path.display().to_string())
                .collect();
        }
        let beside = including.rsplit_once('/').map_or_else(
            || requested.to_owned(),
            |(folder, _)| format!("{folder}/{requested}"),
        );
        let folders =
            rspice_simulation::project_veriloga::build_profile::resolve_veriloga_build_profile(
                self.bundle,
            )
            .map(|resolved| resolved.profile.include_paths)
            .unwrap_or_default();
        std::iter::once(beside)
            .chain(
                folders
                    .into_iter()
                    .map(|folder| format!("{folder}/{requested}")),
            )
            .collect()
    }
}

/// The rows of the Files section: the main file, then each include as the
/// reading of the source reaches it, under the file that writes it. Before
/// the source has been read, the includes the bundle records stand in for
/// it, without their lines. A file the source holds and nothing includes any
/// more, as one with an unsaved edit is held, comes last.
fn file_rows(
    bundle: &ProjectSourceBundle,
    read: Option<&rspice_veriloga::source_reading::SourceReading>,
    project_folder: Option<&std::path::Path>,
    messages: MessageCatalog,
) -> Vec<FileRow> {
    let source = RowSource {
        bundle,
        project_folder,
        messages,
    };
    let root = bundle.root().logical_path();
    let mut rows = vec![source.file(root, 0, None)];
    match read.and_then(|read| Some((read, read.file_index(root)?))) {
        Some((read, file)) => {
            walk_reading(&source, read, file, 1, &mut vec![file], &mut rows);
        }
        None => walk_edges(&source, root, 1, &mut vec![root.to_owned()], &mut rows),
    }
    let left_out = bundle
        .files()
        .iter()
        .map(crate::state::ProjectSourceFile::logical_path)
        .filter(|path| {
            !bundle.is_build_profile(path)
                && !rows.iter().any(|row| match &row.target {
                    FileTarget::File(listed) => {
                        crate::state::project_source_paths_equal(listed, path)
                    }
                    FileTarget::BuiltIn(_) | FileTarget::Missing => false,
                })
        })
        .map(|path| FileRow {
            meta: Some(messages.text(MessageId::SourceNavigatorNotIncluded)),
            ..source.file(path, 0, None)
        })
        .collect::<Vec<_>>();
    rows.extend(left_out);
    rows
}

fn walk_reading(
    source: &RowSource<'_>,
    read: &rspice_veriloga::source_reading::SourceReading,
    file: u32,
    depth: usize,
    walked: &mut Vec<u32>,
    rows: &mut Vec<FileRow>,
) {
    let Some(including) = read.file(file) else {
        return;
    };
    for include in &including.includes {
        let line = include.line as usize;
        match include
            .file
            .and_then(|index| Some((index, read.file(index)?)))
        {
            None => rows.push(source.missing(&include.requested, depth, &including.path, line)),
            Some((_, header)) if header.built_in => {
                if let Some((identity, _)) = source_editing::builtin_header(&header.path) {
                    rows.push(source.built_in(identity, depth, (including.path.clone(), line)));
                }
            }
            Some((index, reached)) => {
                rows.push(source.file(&reached.path, depth, Some((including.path.clone(), line))));
                if !walked.contains(&index) {
                    walked.push(index);
                    walk_reading(source, read, index, depth + 1, walked, rows);
                }
            }
        }
    }
}

/// The files `importer` includes, as the bundle records them, each under
/// the file that includes it. The build profile is Build settings' to
/// edit, so it is no row.
fn walk_edges(
    source: &RowSource<'_>,
    importer: &str,
    depth: usize,
    walked: &mut Vec<String>,
    rows: &mut Vec<FileRow>,
) {
    for dependency in source.bundle.dependencies() {
        let imported = dependency.imported();
        if !crate::state::project_source_paths_equal(dependency.importer(), importer)
            || source.bundle.is_build_profile(imported)
        {
            continue;
        }
        rows.push(source.file(imported, depth, None));
        if !walked
            .iter()
            .any(|walked| crate::state::project_source_paths_equal(walked, imported))
        {
            walked.push(imported.to_owned());
            walk_edges(source, imported, depth + 1, walked, rows);
        }
    }
}

/// The bundle this rail lists: the one every editor host and command resolves,
/// so the rail can never offer the files of a bundle the editor is not showing.
fn active_bundle(model: &Model) -> Option<&crate::state::ProjectSourceBundle> {
    model.workspace.active_source_bundle()
}

fn active_path(model: &Model, code: &SourceEditingState) -> Option<String> {
    source_editing::active_bundle_path(model, code)
}

fn select(model: &Model, code: &mut SourceEditingState, logical_path: &str) {
    source_editing::select_source_document(&model.workspace, code, logical_path);
}

/// What a click in the rail asked for, applied once the rows are painted.
enum RailRequest {
    Select(String),
    /// Open the New file form over the file at the path.
    NewFile(String),
    /// Show the folder in the computer's file manager.
    ShowInFolder(std::path::PathBuf),
    /// Put the path on the clipboard.
    CopyPath(String),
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
                outline_section(ui, &navigation, messages, &mut request);
                if let Some(used_in) = &rail.used_in {
                    clear_last_row(ui, !navigation.outline.is_empty());
                    used_in_section(ui, used_in, messages, &mut request);
                }
            }
            // Inside the area and below the last row: the keys need the whole
            // rail, and the row they land on is scrolled to by this area.
            let _ = rail::traverse(ui, false);
        })
        .noted(ui.ctx());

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
        Some(RailRequest::ShowInFolder(folder)) => {
            return Some(RailAction::ShowInFolder(folder));
        }
        Some(RailRequest::CopyPath(path)) => ui.ctx().copy_text(path),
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

/// The source's files as its includes reach them, with New include file in
/// the section's header.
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
    section_header(ui, &messages.text(rail.files_title), None);
    ui.add_space(lead);
    if let (Some(file_actions), Some(path)) = (rail.actions.as_ref(), rail.active.as_deref()) {
        let band = egui::Rect::from_x_y_ranges(ui.max_rect().x_range(), top..=ui.cursor().top());
        if let Some(action) = header_file_actions(ui, band, file_actions, path, messages) {
            *request = Some(action);
        }
    }
    for row in &rail.files {
        let response = match &row.target {
            FileTarget::Missing => missing_row(ui, row),
            target => {
                // A header open in the editor is what the reader is looking
                // at; no file row claims the editor then.
                let selected = match target {
                    FileTarget::File(path) => {
                        header.is_none() && rail.active.as_deref() == Some(path.as_str())
                    }
                    FileTarget::BuiltIn(identity) => header == Some(*identity),
                    FileTarget::Missing => false,
                };
                let response = schematic_nav_row_indented_response(
                    ui,
                    WorkbenchIcon::Code,
                    &row.name,
                    selected,
                    row.meta.as_deref(),
                    row.depth,
                    false,
                    false,
                    false,
                );
                if let Some(chosen) = file_row_menu(&response, row, messages) {
                    *request = Some(chosen);
                }
                response
            }
        };
        let response = response.on_hover_text(&row.hover);
        if response.clicked()
            && let Some(open) = row.open()
        {
            *request = Some(open);
        }
    }
}

/// A row for an include nothing holds: its icon, name and `not found` in
/// the error colour, on the pitch and inset of every other row.
fn missing_row(ui: &mut Ui, row: &FileRow) -> Response {
    let t = Tokens::get(ui.ctx());
    let (rect, response) = ui.allocate_exact_size(
        Vec2::new(ui.available_width(), SCHEMATIC_NAV_ROW_HEIGHT),
        egui::Sense::click(),
    );
    let meta = row.meta.as_deref().unwrap_or_default();
    let announced = format!("{}, {meta}", row.name);
    response.widget_info(|| {
        egui::WidgetInfo::labeled(
            egui::WidgetType::SelectableLabel,
            ui.is_enabled(),
            &announced,
        )
    });
    if response.hovered() {
        ui.painter().rect_filled(rect, 0.0, t.color.bg_hover);
    }
    let indent = ROW_INDENT * row.depth as f32;
    WorkbenchIcon::Code.paint(
        ui.painter(),
        egui::Rect::from_center_size(
            egui::pos2(rect.left() + 33.5 + indent, rect.center().y),
            Vec2::splat(15.0),
        ),
        t.color.err,
    );
    let meta_font = theme::mono(SCHEMATIC_NAV_META_SIZE, FontWeight::Regular);
    let meta_width = ui
        .painter()
        .layout_no_wrap(meta.to_owned(), meta_font.clone(), t.color.err)
        .size()
        .x;
    let label_left = rect.left() + 47.0 + indent;
    let label_font = theme::sans(SCHEMATIC_NAV_LABEL_SIZE, FontWeight::Regular);
    let shown = elide_text(
        ui,
        &row.name,
        &label_font,
        (rect.right() - 14.0 - meta_width - label_left).max(0.0),
    );
    ui.painter().text(
        egui::pos2(label_left, rect.center().y),
        egui::Align2::LEFT_CENTER,
        shown,
        label_font,
        t.color.err,
    );
    ui.painter().text(
        egui::pos2(rect.right() - 8.0, rect.center().y),
        egui::Align2::RIGHT_CENTER,
        meta,
        meta_font,
        t.color.err,
    );
    theme::paint_focus_ring(ui, &response, rect);
    rail::row(ui, &response, row.depth + 1, None);
    response
}

/// What the file declares, a row per name, grouped by kind under a caption.
/// In a file of several modules each module's groups are under its row, which
/// needs no caption then: a row it heads says it is a module.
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
    let several = navigation.outline.iter().any(|row| row.within_module);
    let mut group = None;
    for row in &navigation.outline {
        // Two steps in: a caption starts left of its rows' icons, and on one
        // step it would start left of the module's icon as well.
        let level = if row.within_module { 2 } else { 0 };
        if group != Some(row.group) {
            if !(several && row.group == SourceOutlineGroup::Module) {
                group_caption(ui, &messages.text(outline_group_title(row.group)), level);
            }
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
                ui.available_width() * 0.75 - name_width - ROW_INDENT * level as f32,
            );
            let response = design_row(
                ui,
                outline_group_icon(row.group),
                &row.name,
                false,
                (!detail.is_empty()).then_some(detail.as_str()),
                level,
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
    level: usize,
) -> Response {
    schematic_nav_row_indented_response(ui, icon, label, selected, meta, level, false, false, false)
}

/// A group's caption in the faint caption tone, on a row shorter than the
/// rows it heads: on a whole row it stood as far from its own rows as from the
/// group above, and the gap above it read as a hole in the list.
fn group_caption(ui: &mut Ui, text: &str, level: usize) {
    let t = Tokens::get(ui.ctx());
    let (rect, response) = ui.allocate_exact_size(
        Vec2::new(ui.available_width().max(1.0), GROUP_CAPTION_HEIGHT),
        egui::Sense::hover(),
    );
    ui.painter().text(
        egui::pos2(
            rect.left() + GROUP_CAPTION_LEFT + ROW_INDENT * level as f32,
            rect.center().y,
        ),
        egui::Align2::LEFT_CENTER,
        text,
        theme::sans(tokens::FS_0, FontWeight::Regular),
        t.color.text_faint,
    );
    response
        .widget_info(|| egui::WidgetInfo::labeled(egui::WidgetType::Label, ui.is_enabled(), text));
}

/// How far a row stands in from the one it belongs under, as the navigator's
/// own rows step.
const ROW_INDENT: f32 = 14.0;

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
            0,
        )
        .on_hover_text(usage.schematic.display_path());
        if response.clicked() {
            *request = Some(RailRequest::OpenInstance(usage.clone()));
        }
    }
}

#[cfg(test)]
mod tests;
