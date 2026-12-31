//! Hierarchical design document surface.

mod tool_options;

use std::sync::Arc;

use egui::{Context, Id, Key, Modifiers, Order, Rect, Response, Sense, Stroke, Ui, Vec2};

use super::DesignFeature;
use super::navigator::sheets::{SheetRow, sheet_rows};
use crate::schematic::view::{
    CanvasFacts, CanvasFrame, DesignSurfaceRequest, canvas_frame_in, paint_others,
};
use crate::state::ViewType;
use crate::state::workspace::DocumentOccurrence;
use crate::ui::theme::{self, FontWeight};
use crate::ui::tokens::{self, Tokens};
use crate::ui::widgets::MenuRow;
use crate::workbench::app::schematic::edit_authority::ReadOnlyCause;
use crate::workbench::app::symbol_editor_copy_available;
use crate::workbench::app_state::Model;
use crate::workbench::framework::feature::{CloudSessionPort, Cx};
use crate::workbench::framework::requests::SheetRequest;

use super::super::design_system::{Problem, WorkbenchIcon, empty_state, paint_problem_mark};

/// The surface the design feature registers: the document in front, in the
/// feature's context. A canvas document leaves where it drew for the touch
/// strip, which the shell draws once the document has.
pub(in crate::workbench) fn show_surface(cx: &mut Cx<'_, DesignFeature>, ui: &mut Ui) {
    if std::mem::take(&mut cx.state.canvas_takes_keyboard) {
        crate::workbench::app_state::request_engineering_canvas_focus(ui.ctx());
    }
    let view_type = cx.model.workspace.content.active_view_type();
    cx.state.touch_strip_canvas = show_document(ui, cx, view_type);
}

/// Draw the active document below its tabs, banners and tool options.
/// Return the canvas bounds for the touch strip.
fn show_document(
    ui: &mut Ui,
    cx: &mut Cx<'_, DesignFeature>,
    view_type: Option<ViewType>,
) -> Option<Rect> {
    // A project this window opened read-only says why, and what to do about
    // it, under the toolbar, so the document's banner waits until the
    // project is writable.
    if cx.model.safe_mode.opened_read_only.is_none() {
        read_only_banner(ui, cx.model, cx.wb);
    }
    schematic_header(ui, &mut canvas_frame_in(cx));
    pick_banner(ui, cx.wb);
    tool_options::show(ui, cx.model, cx.state);
    let content_rect = ui.available_rect_before_wrap();
    let symbols = cx.handles.symbols;
    let Some(view_type) = view_type else {
        no_open_document(ui, cx.model);
        return None;
    };
    let mut canvas = None;
    match view_type {
        ViewType::Schematic | ViewType::Testbench => {
            crate::schematic::view::render_schematic_view(ui, &mut canvas_frame_in(cx), symbols);
            show_others(ui, cx, content_rect);
            canvas = Some(content_rect);
        }
        ViewType::Symbol => {
            canvas = crate::schematic::symbol_editor::show(ui, &mut canvas_frame_in(cx), symbols);
        }
        // A Verilog, Verilog-A or Verilog-AMS view is a document, not a
        // drawing: it is no level of a descent, and its own heading and the
        // navigator's path already name it. A crumb floating over the source
        // would only cover the first line.
        ViewType::VerilogA | ViewType::VerilogAms | ViewType::Verilog | ViewType::SystemVerilog => {
            return None;
        }
        ViewType::Spice => {
            source_reference_document(ui, cx.model, view_type);
        }
        view_type => unsupported_document(ui, cx.model, view_type),
    }
    live_chip(ui.ctx(), cx.peers.cloud_session(), content_rect);
    canvas
}

fn live_chip_id() -> Id {
    Id::new("workbench.design.live-session-chip")
}

/// What stands in the corner of the canvas over the drawing.
pub fn canvas_corner(ctx: &Context) -> impl Iterator<Item = Rect> {
    [live_chip_id()].into_iter().filter_map(|id| {
        ctx.memory(|memory| {
            let layer = egui::LayerId::new(Order::Middle, id);
            let shown = memory.areas().is_visible(&layer);
            memory.area_rect(id).filter(|_| shown)
        })
    })
}

/// Paint what the others in the live session do on the drawing in front.
fn show_others(ui: &Ui, cx: &mut Cx<'_, DesignFeature>, canvas: Rect) {
    let view = cx.model.workspace.content.active_key();
    let page = cx.model.active_sheet_id();
    let people = cx.peers.cloud_session().others_on(&view, page);
    let covered: Vec<Rect> = canvas_corner(ui.ctx()).collect();
    paint_others(
        ui,
        &mut canvas_frame_in(cx),
        canvas,
        &covered,
        &view,
        &people,
    );
}

/// Keep the live session notice in the corner of the drawing.
fn live_chip(ctx: &Context, cloud: &dyn CloudSessionPort, canvas: Rect) {
    let Some(says) = cloud.drawing_notice() else {
        return;
    };
    let t = Tokens::get(ctx);
    let font = theme::sans(BREADCRUMB_FONT_SIZE, FontWeight::Regular);
    let at = canvas.min + LIVE_CHIP_OFFSET;
    egui::Area::new(live_chip_id())
        .order(Order::Middle)
        .fixed_pos(at)
        .constrain_to(canvas)
        .show(ctx, |ui| {
            on_canvas(&t).show(ui, |ui| {
                ui.set_max_width(canvas.width() - 2.0 * LIVE_CHIP_OFFSET.x - 18.0);
                ui.set_min_height(LIVE_CHIP_HEIGHT);
                ui.with_layout(egui::Layout::left_to_right(egui::Align::Center), |ui| {
                    let says = egui::RichText::new(says).font(font).color(t.color.text);
                    ui.add(egui::Label::new(says).selectable(false));
                });
            });
        });
}

/// The frame of what stands over the canvas in its corner.
fn on_canvas(t: &Tokens) -> egui::Frame {
    egui::Frame::new()
        .fill(with_alpha(t.color.bg_panel, 240))
        .stroke(Stroke::new(1.0, t.color.border))
        .corner_radius(t.radius)
        .inner_margin(egui::Margin::symmetric(LIVE_CHIP_INSET, 0))
        .shadow(t.shadow())
}

/// Dimensions of the live session notice.
const LIVE_CHIP_OFFSET: Vec2 = Vec2::new(10.0, 9.0);
const LIVE_CHIP_HEIGHT: f32 = 27.0;
const LIVE_CHIP_INSET: i8 = 9;

/// Side of a canvas banner's problem mark, sized to the banner's text.
const CANVAS_BANNER_MARK_SIDE: f32 = 12.0;
const CANVAS_BANNER_MARK_GAP: f32 = 7.0;
const BREADCRUMB_FONT_SIZE: f32 = tokens::FS_1;
const BREADCRUMB_SEPARATOR: f32 = 22.0;
const BREADCRUMB_ELISION: &str = "\u{2026}";

/// A label and the optional occurrence level it opens.
///
/// `level` is the argument `focus_workspace_breadcrumb` takes, so a
/// crumb navigates through the occurrence routes rather than by rewriting the
/// derived hierarchy projection. A crumb that names something other than a
/// level — the library the design root lives in, the view that is open, the
/// elision that stands for crumbs there was no room for — carries none and is
/// not a place you can go.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BreadcrumbCrumb {
    pub label: String,
    pub level: Option<usize>,
}

impl BreadcrumbCrumb {
    /// A crumb that names something other than an occurrence level.
    fn label_only(label: impl Into<String>) -> Self {
        Self {
            label: label.into(),
            level: None,
        }
    }
}

/// The hierarchy path and sheet picker share a row below the document tabs.
/// A single-sheet root has no navigation to show and keeps the canvas height.
pub fn schematic_header(ui: &mut Ui, canvas: &mut CanvasFrame<'_>) {
    let in_place = symbol_in_place_breadcrumb_segments(&canvas.facts());
    let leaves_in_place = in_place.is_some();
    let sheets = sheet_rows(canvas.model);
    let current_sheet = canvas
        .model
        .active_sheet_id()
        .and_then(|id| sheets.iter().find(|row| row.id == id));
    let nested = matches!(
        canvas.model.workspace.content.active_view_type(),
        Some(ViewType::Schematic | ViewType::Testbench)
    ) && !canvas.model.workspace.content.occurrence_path().is_root();
    if !leaves_in_place && current_sheet.is_none() && !nested {
        occurrence_scope_banner(ui, canvas.model);
        return;
    }
    let t = Tokens::get(ui.ctx());
    let (row, _) = ui.allocate_exact_size(egui::vec2(ui.available_width(), 34.0), Sense::hover());
    ui.painter().rect_filled(row, 0.0, t.color.bg_inset);
    ui.painter().hline(
        row.x_range(),
        row.bottom() - 0.5,
        Stroke::new(1.0, t.color.border),
    );
    let mut room = row.shrink2(egui::vec2(12.0, 0.0));
    let occurrences = master_occurrence_paths(canvas.model);
    if occurrences.len() > 1 {
        let message = format!(
            "Edits apply to all {} instances of {}.",
            occurrences.len(),
            canvas.model.workspace.content.active_view.cell
        );
        let label = ui.painter().layout_no_wrap(
            message,
            theme::sans(tokens::FS_1, FontWeight::Regular),
            t.color.text_dim,
        );
        let start = room.right() - label.size().x;
        let mark =
            Rect::from_center_size(egui::pos2(start - 13.0, room.center().y), Vec2::splat(12.0));
        // Leave enough space for a parent link, the current instance and
        // the sheet picker. In narrower panes the warning gets its own row.
        if mark.left() - room.left() > 320.0 {
            paint_problem_mark(ui.painter(), mark, Problem::Warning);
            ui.painter().galley(
                egui::pos2(start, room.center().y - label.size().y * 0.5),
                label,
                t.color.text_dim,
            );
            ui.interact(
                room.with_min_x(mark.left()),
                ui.id().with("shared-instances"),
                Sense::hover(),
            )
            .on_hover_ui(|ui| {
                ui.label(occurrences.join("\n"));
            });
            room = room.with_max_x(mark.left() - 24.0);
        } else {
            occurrence_scope_banner(ui, canvas.model);
        }
    }
    if room.width() < 36.0 {
        return;
    }
    let full = in_place.unwrap_or_else(|| hierarchy_breadcrumb_segments(canvas.model));
    // The full spelling remains available on hover. In the header only
    // occurrence levels distinguish one instance of a cell from another.
    let tooltip = full
        .iter()
        .map(|c| c.label.as_str())
        .collect::<Vec<_>>()
        .join(" / ");
    let path = &full[1..full.len() - 1];
    let path = if path.len() > 1 { path } else { &[] };
    let editable = !canvas.model.drawing_in_front_read_only();
    // A level of the parent is a way out of the in-place edit, which holds
    // while something is still being drawn: its crumbs say so.
    let held = leaves_in_place
        .then(|| canvas.design.symbol.editor.draft_activity())
        .flatten()
        .map(crate::workbench::app::actions::workspace::symbol_in_place::still_editing);
    let mut focused_level = None;
    let mut sheet_request = None;
    let mut header = ui.new_child(
        egui::UiBuilder::new()
            .id_salt("design.document-path")
            .max_rect(room)
            .layout(egui::Layout::left_to_right(egui::Align::Center)),
    );
    header.shrink_clip_rect(room);
    header.spacing_mut().item_spacing = Vec2::ZERO;
    // Reserve the separator and caret before eliding long paths.
    let reserve = current_sheet.map_or(0.0, |sheet| {
        (crumb_width(&header, &sheet.name, FontWeight::Medium)
            + 24.0
            + BREADCRUMB_CARET
            + BREADCRUMB_CARET_GAP)
            .min(room.width() * 0.5)
    });
    let shown = crumbs_within(&header, path, (header.available_width() - reserve).max(0.0));
    for (index, crumb) in shown.iter().enumerate() {
        if index > 0 {
            let (gap, _) =
                header.allocate_exact_size(egui::vec2(BREADCRUMB_SEPARATOR, 14.0), Sense::hover());
            WorkbenchIcon::ChevronRight.paint(
                header.painter(),
                Rect::from_center_size(gap.center(), Vec2::splat(12.0)),
                t.color.text_dim,
            );
        }
        if breadcrumb_crumb(
            &mut header,
            &t,
            crumb,
            index + 1 == shown.len(),
            held.as_deref(),
            &tooltip,
        ) && let Some(level) = crumb.level
        {
            focused_level = Some(level);
        }
    }
    if let Some(sheet) = current_sheet {
        if !path.is_empty() {
            let (gap, _) = header.allocate_exact_size(egui::vec2(24.0, 16.0), Sense::hover());
            header.painter().vline(
                gap.center().x,
                gap.y_range(),
                Stroke::new(1.0, t.color.border),
            );
        }
        let width = header.available_width();
        sheet_request = sheet_part(&mut header, &t, &sheets, sheet, editable, width);
    }
    if let Some(request) = sheet_request {
        canvas.workbench.outbox.push(request);
        crate::workbench::app_state::return_engineering_canvas_focus(ui.ctx());
    }

    match focused_level {
        // A level of the parent is a way out of the in-place edit, which
        // holds while something is still being drawn.
        Some(level) if leaves_in_place => {
            canvas
                .design
                .navigation_parts(canvas.model, canvas.workbench, canvas.runs)
                .request_symbol_in_place_exit(
                    crate::workbench::app::actions::workspace::symbol_in_place::SymbolInPlaceExit::Level(
                        level,
                    ),
                );
        }
        Some(level) => canvas
            .design
            .navigation_parts(canvas.model, canvas.workbench, canvas.runs)
            .focus_workspace_breadcrumb(level),
        None => {}
    }
}

/// The picker's caret after the sheet's name: its side, and its gap.
const BREADCRUMB_CARET: f32 = 10.0;
const BREADCRUMB_CARET_GAP: f32 = 4.0;

/// The sheet selector stays visible even if the path has to shorten.
fn sheet_part(
    ui: &mut Ui,
    t: &Tokens,
    sheets: &[SheetRow],
    current: &SheetRow,
    editable: bool,
    width: f32,
) -> Option<SheetRequest> {
    let font = theme::sans(BREADCRUMB_FONT_SIZE, FontWeight::Medium);
    let room = (width - BREADCRUMB_CARET_GAP - BREADCRUMB_CARET).max(0.0);
    let name = rspice_ui_kit::panels::elide_middle(ui, &current.name, &font, room);
    let galley = ui.painter().layout_no_wrap(name, font, t.color.text);
    let (rect, response) = ui.allocate_exact_size(
        egui::vec2(
            galley.size().x + BREADCRUMB_CARET_GAP + BREADCRUMB_CARET,
            ui.available_height().min(26.0),
        ),
        Sense::click(),
    );
    response.widget_info(|| {
        egui::WidgetInfo::labeled(egui::WidgetType::ComboBox, true, current.name.as_str())
    });
    ui.painter().galley(
        egui::pos2(rect.left(), rect.center().y - galley.size().y * 0.5),
        galley,
        t.color.text,
    );
    WorkbenchIcon::ChevronDown.paint(
        ui.painter(),
        Rect::from_center_size(
            egui::pos2(rect.right() - BREADCRUMB_CARET * 0.5, rect.center().y),
            Vec2::splat(BREADCRUMB_CARET),
        ),
        t.color.text_dim,
    );
    if response.hovered() || response.has_focus() {
        ui.painter().hline(
            rect.x_range(),
            rect.bottom() - 1.0,
            Stroke::new(1.0, t.color.accent),
        );
    }
    theme::paint_focus_ring_outset(ui, &response, rect);

    let response = response.on_hover_text(current.announced());
    let labels: Vec<String> = sheets.iter().map(SheetRow::announced).collect();
    let new_sheet = MenuRow::command("New sheet").enabled(editable);
    // As wide as its widest row, and never narrower than the name it opens
    // from.
    let width = labels
        .iter()
        .map(|label| MenuRow::radio(label, false).width(ui))
        .fold(new_sheet.width(ui).max(rect.width()), f32::max);
    let mut picked = None;
    crate::ui::widgets::menu_popup(&response)
        .align(egui::RectAlign::BOTTOM_START)
        .width(width)
        .show(|ui| {
            let labels: Vec<&str> = labels.iter().map(String::as_str).collect();
            let chosen = sheets
                .iter()
                .position(|sheet| sheet.id == current.id)
                .unwrap_or_default();
            if let Some(index) = crate::ui::widgets::menu_radio_rows(ui, &labels, chosen, false)
                && index != chosen
            {
                picked = Some(SheetRequest::Open(sheets[index].id));
            }
            crate::ui::widgets::menu_separator(ui);
            if new_sheet.show(ui).clicked() {
                picked = Some(SheetRequest::NewAfter(current.id));
            }
        });
    picked
}

/// The parent's whole occurrence path, then the instance whose symbol is
/// edited in place and the symbol view, while one is.
fn symbol_in_place_breadcrumb_segments(facts: &CanvasFacts<'_>) -> Option<Vec<BreadcrumbCrumb>> {
    let session = facts.symbol_in_place()?;
    let occurrence = facts
        .model
        .workspace
        .content
        .open_views
        .iter()
        .find(|open| open.reference == session.parent)
        .map(|open| open.occurrence.clone())
        .unwrap_or_else(|| DocumentOccurrence::rooted(session.parent.clone()));
    let mut crumbs = vec![BreadcrumbCrumb::label_only(occurrence.root.library.clone())];
    crumbs.extend((0..occurrence.depth()).map(|level| occurrence_level_crumb(&occurrence, level)));
    crumbs.push(BreadcrumbCrumb::label_only(format!(
        "{} \u{00b7} {}",
        session.instance_name, session.symbol.cell
    )));
    crumbs.push(BreadcrumbCrumb::label_only(session.symbol.view.clone()));
    Some(crumbs)
}

/// Ancestors are links. While a symbol edit is in flight, pressing a
/// disabled ancestor explains what must be finished first.
fn breadcrumb_crumb(
    ui: &mut Ui,
    t: &Tokens,
    crumb: &BreadcrumbCrumb,
    current: bool,
    held: Option<&str>,
    tooltip: &str,
) -> bool {
    let held = held.filter(|_| !current);
    if let (Some(reason), Some(_)) = (held, crumb.level) {
        let text = egui::RichText::new(crumb.label.as_str())
            .font(theme::sans(BREADCRUMB_FONT_SIZE, FontWeight::Medium))
            .color(t.color.text_faint);
        // accessibility-pointer-shim: a greyed crumb takes no focus; its
        // sense only hears a press, to say why the level cannot be opened.
        let response = ui.add_enabled(
            false,
            egui::Label::new(text)
                .selectable(false)
                .sense(Sense::click()),
        );
        response.widget_info(|| {
            egui::WidgetInfo::labeled(egui::WidgetType::Link, false, crumb.label.as_str())
        });
        if crate::ui::widgets::pressed_while_disabled(ui, &response) {
            crate::ui::widgets::refuse_press(ui.ctx(), reason);
        }
        response.on_disabled_hover_text(reason);
        return false;
    }
    let navigable = !current && crumb.level.is_some();
    let text = egui::RichText::new(crumb.label.as_str())
        .font(theme::sans(BREADCRUMB_FONT_SIZE, FontWeight::Medium))
        .color(if current {
            t.color.text
        } else {
            t.color.text_dim
        });
    let mut label = egui::Label::new(text).selectable(false).truncate();
    if navigable {
        label = label.sense(Sense::click());
    }
    let response = ui.add(label).on_hover_text(tooltip);
    if !navigable {
        return false;
    }
    let response = response.on_hover_cursor(egui::CursorIcon::PointingHand);
    response.widget_info(|| {
        egui::WidgetInfo::labeled(egui::WidgetType::Link, true, crumb.label.as_str())
    });
    if response.hovered() || response.has_focus() {
        ui.painter().hline(
            response.rect.x_range(),
            response.rect.bottom() - 1.0,
            Stroke::new(1.0, t.color.accent),
        );
    }
    theme::paint_focus_ring_outset(ui, &response, response.rect);
    activated(ui, &response)
}

/// Whether a focusable crumb was clicked or activated from the keyboard.
///
/// The key is consumed here so the canvas behind the breadcrumb does not also
/// act on the same press.
fn activated(ui: &Ui, response: &Response) -> bool {
    if response.clicked() {
        return true;
    }
    response.has_focus()
        && ui.input_mut(|input| {
            input.consume_key(Modifiers::NONE, Key::Enter)
                || input.consume_key(Modifiers::NONE, Key::Space)
        })
}

/// The crumbs that fit `available`, eliding from the second position inward.
///
/// The design root and the deepest levels are what say where an edit lands, so
/// they are the last things given up; what disappears first is the middle of a
/// long descent, replaced by one elision crumb.
fn crumbs_within(ui: &Ui, crumbs: &[BreadcrumbCrumb], available: f32) -> Vec<BreadcrumbCrumb> {
    let widths: Vec<f32> = crumbs
        .iter()
        .map(|crumb| crumb_width(ui, &crumb.label, FontWeight::Medium))
        .collect();
    let separator = BREADCRUMB_SEPARATOR;
    let elision = crumb_width(ui, BREADCRUMB_ELISION, FontWeight::Medium);
    let row = |kept: &[usize], elided: bool| -> f32 {
        let painted = kept.len() + usize::from(elided);
        kept.iter().map(|index| widths[*index]).sum::<f32>()
            + if elided { elision } else { 0.0 }
            + separator * painted.saturating_sub(1) as f32
    };

    let mut kept: Vec<usize> = (0..crumbs.len()).collect();
    let mut elided = false;
    // Keep the root link and the current instance as the path shortens.
    while row(&kept, elided) > available && kept.len() > 2 {
        kept.remove(1);
        elided = true;
    }

    let mut shown = Vec::with_capacity(kept.len() + 1);
    for (position, index) in kept.into_iter().enumerate() {
        if position == 1 && elided {
            shown.push(BreadcrumbCrumb::label_only(BREADCRUMB_ELISION));
        }
        shown.push(crumbs[index].clone());
    }
    // Leave the root link usable even with long cell names in narrow panes.
    if shown.len() > 1 && row(&[0, crumbs.len() - 1], elided) > available {
        if elided {
            shown.remove(1);
        }
        let font = theme::sans(BREADCRUMB_FONT_SIZE, FontWeight::Medium);
        let room = (available - separator).max(0.0);
        let root = widths[0].min(room * 0.35);
        let last = shown.len() - 1;
        shown[0].label = rspice_ui_kit::panels::elide_middle(ui, &shown[0].label, &font, root);
        shown[last].label =
            rspice_ui_kit::panels::elide_middle(ui, &shown[last].label, &font, room - root);
    }
    shown
}

fn crumb_width(ui: &Ui, text: &str, weight: FontWeight) -> f32 {
    ui.painter()
        .layout_no_wrap(
            text.to_owned(),
            theme::sans(BREADCRUMB_FONT_SIZE, weight),
            egui::Color32::PLACEHOLDER,
        )
        .size()
        .x
}

/// The full path used for navigation and the document tooltip.
pub fn hierarchy_breadcrumb_segments(model: &Model) -> Vec<BreadcrumbCrumb> {
    let active = &model.workspace.content.active_view;
    let occurrence = model
        .workspace
        .content
        .active_occurrence()
        .cloned()
        .unwrap_or_else(|| DocumentOccurrence::rooted(active.clone()));
    let deepest = occurrence.depth() - 1;
    let mut crumbs = Vec::with_capacity(occurrence.depth() + 2);
    // The tooltip includes the library and view around the occurrence levels.
    crumbs.push(BreadcrumbCrumb::label_only(occurrence.root.library.clone()));
    for level in 0..=deepest {
        crumbs.push(occurrence_level_crumb(&occurrence, level));
    }
    crumbs.push(BreadcrumbCrumb::label_only(active.view.clone()));
    crumbs
}

/// One occurrence level as a crumb: the instance stepped through and the master
/// it opened, always both.
///
/// `X1` and `X2` of one master are the same word in every reading of the design
/// that drops the master, and the master alone is the same word at every one of
/// its occurrences — so a crumb that names only one of the two names something
/// other than the level it opens.
fn occurrence_level_crumb(occurrence: &DocumentOccurrence, level: usize) -> BreadcrumbCrumb {
    let label = level
        .checked_sub(1)
        .and_then(|step| occurrence.steps.get(step))
        .map_or_else(
            || occurrence.root.cell.clone(),
            |step| format!("{} \u{00b7} {}", step.instance_name, step.master.cell),
        );
    BreadcrumbCrumb {
        label,
        level: Some(level),
    }
}

fn with_alpha(color: egui::Color32, alpha: u8) -> egui::Color32 {
    egui::Color32::from_rgba_unmultiplied(color.r(), color.g(), color.b(), alpha)
}

/// Say when an edit to the open document lands on more than one occurrence.
///
/// A master instantiated once is the ordinary case and needs no words. A master
/// instantiated more than once is the case where an edit that looks local is
/// not, so the canvas says so beside the read-only marking — before the edit
/// rather than after it — and names every occurrence it will reach on hover.
///
/// [`master_occurrence_paths`] is the one derivation of that scope.
pub fn occurrence_scope_banner(ui: &mut Ui, model: &Model) {
    let occurrences = master_occurrence_paths(model);
    if occurrences.len() < 2 {
        return;
    }
    canvas_banner(
        ui,
        Problem::Warning,
        &format!(
            "Edits here apply to all {} occurrences of {}.",
            occurrences.len(),
            model.workspace.content.active_view.cell
        ),
    )
    .on_hover_ui(|ui| {
        ui.label(occurrences.join("\n"));
    });
}

/// Every occurrence the open document's master is instantiated at, in path
/// order.
///
/// This is the one derivation of how far an edit here reaches. The canvas
/// strip states it, and no surface counts instances for itself.
///
/// The design projection is the authority. It is the same value a run is
/// prepared from, memoized on the content it derives from, so the number a
/// surface states is the number the deck emits rather than the result of a
/// second hierarchy walk. A projection that does not resolve yields nothing
/// rather than a guess: an edit whose scope cannot be established is not
/// announced as landing anywhere in particular.
///
/// The document's occurrence ends at its own reference by construction, so
/// the master asked about is `active_view`. The projection derives the list
/// once and holds it, so the banner over an unchanged design walks nothing.
pub fn master_occurrence_paths(model: &Model) -> Arc<[String]> {
    let Ok(projection) = model.design_projection_through_gesture() else {
        return Arc::from([]);
    };
    projection.occurrences_of(&model.workspace.content.active_view)
}

/// Say why the open document cannot be edited, and how to lift it.
///
/// The tab already names the document, so the banner states the cause and
/// the route out of it rather than repeating the path. Each of the owners
/// of the refusal is lifted a different way: another session editing the
/// library file names its holder, until they let go; a file another writer
/// saved is loaded, or chosen to be written over; a read-only reference was
/// the reader's own choice, so its banner makes the document editable in
/// place, as Virtuoso's Make Editable does; a cell of a read-only library,
/// or whose file may not be written, is copied into a project library, as
/// KiCad's Save As does.
fn read_only_banner(
    ui: &mut Ui,
    model: &mut Model,
    wb: &mut crate::workbench::state::WorkbenchSession,
) {
    let Some(cause) = model.active_view_read_only_cause() else {
        return;
    };
    let message = match cause {
        ReadOnlyCause::Project => {
            "Safe mode opened this project read-only. Restart without safe mode to edit.".to_owned()
        }
        ReadOnlyCause::HierarchyReference => "Opened as a read-only reference.".to_owned(),
        ReadOnlyCause::LockedElsewhere => model
            .active_view_locked_elsewhere()
            .map(|lock| {
                format!(
                    "Being edited by {}. Read only until they save or close it.",
                    lock.holder()
                )
            })
            .unwrap_or_default(),
        ReadOnlyCause::ChangedOnDisk => format!(
            "{} changed on disk since it was opened here. Read only until you refresh it \
             or keep your version.",
            model.workspace.content.active_view.cell
        ),
        ReadOnlyCause::FileMarkedReadOnly => format!(
            "The file of {} is marked read-only.",
            model.workspace.content.active_view.cell
        ),
        ReadOnlyCause::FileNotWritable => format!(
            "Read only: you have no right to write the file of {}.",
            model.workspace.content.active_view.cell
        ),
        // The banner's button is the way out: it copies the cell.
        ReadOnlyCause::ReadOnlyLibrary => format!(
            "Read only: {} is a read-only library.",
            model.workspace.content.active_view.library
        ),
        // The live session notice says it.
        ReadOnlyCause::LiveSession => return,
    };
    let view = model.workspace.content.active_view.clone();
    let actions = match cause {
        ReadOnlyCause::HierarchyReference => vec![("Make editable", None)],
        ReadOnlyCause::ChangedOnDisk => vec![
            (
                "Refresh",
                (!model.view_file_reads(&view))
                    .then_some("This version of RSpice cannot read the file on disk."),
            ),
            ("Keep my version", None),
        ],
        // With no library to copy it into, the button is greyed with why.
        ReadOnlyCause::ReadOnlyLibrary
        | ReadOnlyCause::FileMarkedReadOnly
        | ReadOnlyCause::FileNotWritable
            if symbol_editor_copy_available(model) =>
        {
            vec![(
                "Copy to project library\u{2026}",
                model
                    .own_writable_library()
                    .is_none()
                    .then_some("The project has no library of its own to copy into."),
            )]
        }
        _ => Vec::new(),
    };
    let (_, clicked) = canvas_banner_with_actions(
        ui,
        BannerMark::Problem(Problem::Warning),
        &message,
        &actions,
    );
    let Some(clicked) = clicked else {
        return;
    };
    match cause {
        // The project's copy-cell dialog opens once the surface has drawn.
        ReadOnlyCause::ReadOnlyLibrary
        | ReadOnlyCause::FileMarkedReadOnly
        | ReadOnlyCause::FileNotWritable => {
            wb.outbox
                .push(DesignSurfaceRequest::CopyToProjectLibrary(view));
        }
        ReadOnlyCause::ChangedOnDisk => {
            let Some((library, file)) = model.editable_cellview_file(&view) else {
                return;
            };
            if clicked == 0 {
                wb.outbox
                    .push(DesignSurfaceRequest::RefreshLibraryFile { library, file });
                return;
            }
            match model.keep_my_library_file(&library, &file) {
                Ok(()) => wb.prompt(format!(
                    "{} is editable. Saving your edits replaces the version on disk.",
                    view.display_path()
                )),
                Err(refusal) => wb.prompt_warning(refusal),
            }
        }
        ReadOnlyCause::HierarchyReference => {
            model
                .workspace
                .content
                .set_active_read_only_reference(false);
            wb.prompt(format!("{} is editable.", view.display_path()));
        }
        // Lifted elsewhere: their banners have no button.
        ReadOnlyCause::Project | ReadOnlyCause::LockedElsewhere | ReadOnlyCause::LiveSession => {}
    }
}

/// While a field in another workspace waits for a name from the drawing,
/// say what to click and for what, and how many names the pick has given
/// while it keeps taking clicks. Its button ends the pick as Escape does,
/// back where the field stands: Done for a pick that keeps taking clicks,
/// Cancel for one that ends at its answer.
fn pick_banner(ui: &mut Ui, wb: &mut crate::workbench::state::WorkbenchSession) {
    let Some(request) = wb.schematic_pick.armed() else {
        return;
    };
    let what = request.kind.what();
    let (message, action) = if request.repeat {
        let picked = match wb.schematic_pick.picked() {
            0 => "None picked yet.".to_owned(),
            count => format!("{count} picked."),
        };
        (
            format!(
                "Click {what} on the schematic for {}, as many as you need. {picked}",
                request.label
            ),
            "Done",
        )
    } else {
        (
            format!("Click {what} on the schematic for {}.", request.label),
            "Cancel",
        )
    };
    let (_, pressed) =
        canvas_banner_with_actions(ui, BannerMark::Pick, &message, &[(action, None)]);
    if pressed.is_some()
        && let Some(pick) = wb.schematic_pick.cancel()
    {
        wb.activate(pick.return_to);
    }
}

/// What leads a canvas banner.
#[derive(Debug, Clone, Copy)]
enum BannerMark {
    /// A problem's mark, in its colour.
    Problem(Problem),
    /// A pick's, the mark on the button that armed it.
    Pick,
}

/// One banner over the canvas: a problem's mark, then the words in the
/// ordinary tone on the panel's own inset, which runs the page's whole
/// width however short the words are.
fn canvas_banner(ui: &mut Ui, problem: Problem, message: &str) -> egui::Response {
    canvas_banner_with_actions(ui, BannerMark::Problem(problem), message, &[]).0
}

/// [`canvas_banner`] with buttons after the words that lift what it
/// reports, and which of them was pressed. A button with a reason beside its
/// label is greyed, saying it on hover.
fn canvas_banner_with_actions(
    ui: &mut Ui,
    lead: BannerMark,
    message: &str,
    actions: &[(&str, Option<&str>)],
) -> (egui::Response, Option<usize>) {
    let t = Tokens::get(ui.ctx());
    egui::Frame::new()
        .fill(t.color.bg_inset)
        .inner_margin(egui::Margin::symmetric(12, 6))
        .show(ui, |ui| {
            // A frame shrinks to its content: without this the fill stops
            // after the last word and the band reads as broken.
            ui.set_min_width(ui.available_width());
            ui.horizontal(|ui| {
                ui.spacing_mut().item_spacing.x = CANVAS_BANNER_MARK_GAP;
                let (mark, _) = ui.allocate_exact_size(
                    egui::vec2(CANVAS_BANNER_MARK_SIDE, CANVAS_BANNER_MARK_SIDE),
                    egui::Sense::hover(),
                );
                match lead {
                    BannerMark::Problem(problem) => paint_problem_mark(ui.painter(), mark, problem),
                    BannerMark::Pick => {
                        crate::ui::icons::Icon::Select.paint(ui.painter(), mark, t.color.text_dim)
                    }
                }
                let words = ui.label(message);
                let mut pressed = None;
                for (at, (action, refusal)) in actions.iter().enumerate() {
                    let button = crate::ui::widgets::Button::new(*action)
                        .enabled(refusal.is_none())
                        .show(ui);
                    let button = match refusal {
                        Some(reason) => button.on_disabled_hover_text(*reason),
                        None => button,
                    };
                    if button.clicked() {
                        pressed = Some(at);
                    }
                }
                (words, pressed)
            })
            .inner
        })
        .inner
}

/// A SPICE or Verilog view, which names a source by reference.
///
/// Neither language can own a project source bundle — only Verilog-A can — so
/// there is no project text to edit here. The view's text lives in the file it
/// is bound to and is read when the design is netlisted; the page says that,
/// and which file, rather than pointing at another workspace that could not
/// show it either.
fn source_reference_document(ui: &mut Ui, model: &Model, view_type: ViewType) {
    let reference = &model.workspace.content.active_view;
    let bound_file = model
        .library_manager
        .get_library(&reference.library)
        .and_then(|library| library.get_cell(&reference.cell))
        .and_then(|cell| cell.get_view(&reference.view))
        .and_then(|view| view.file_path.as_deref());
    let description = bound_file.map_or_else(
        || {
            format!(
                "{} has no source file bound to it.",
                reference.display_path()
            )
        },
        |path| {
            format!(
                "{} is bound to {}. Its text is read from that file when the design is netlisted; the project does not hold an editable copy.",
                reference.display_path(),
                path.display()
            )
        },
    );
    empty_state(
        ui,
        match view_type {
            ViewType::Spice => super::super::design_system::WorkbenchIcon::Netlist,
            _ => super::super::design_system::WorkbenchIcon::Code,
        },
        &format!("{} view", view_type.caption()),
        &description,
    );
}

/// The page while the active view is no open document: nothing is drawn as
/// if it were one.
fn no_open_document(ui: &mut Ui, model: &Model) {
    empty_state(
        ui,
        super::super::design_system::WorkbenchIcon::File,
        "No open document",
        &format!(
            "{} is not open. Open it from the Library.",
            model.workspace.content.active_display_path()
        ),
    );
}

fn unsupported_document(ui: &mut Ui, model: &Model, view_type: ViewType) {
    empty_state(
        ui,
        super::super::design_system::WorkbenchIcon::File,
        &format!("{} view", view_type.display_name()),
        &format!(
            "{} is registered in the project and available for downstream integrations.",
            model.workspace.content.active_display_path()
        ),
    );
}

#[cfg(any(test, feature = "test-support"))]
pub mod tests {
    use super::*;
    #[cfg(test)]
    use crate::workbench::design::test_host::DesignTestHost;

    #[cfg(test)]
    fn crumb_labels(state: &DesignTestHost) -> Vec<String> {
        hierarchy_breadcrumb_segments(&state.model)
            .into_iter()
            .map(|crumb| crumb.label)
            .collect()
    }

    pub fn descended(model: &mut crate::workbench::app_state::Model, instance: &str, cell: &str) {
        model.workspace.descend_into(
            instance.to_owned(),
            crate::state::CellViewRef::new("user", cell, "schematic"),
            ViewType::Schematic,
        );
    }

    #[test]
    fn the_full_breadcrumb_names_the_root_cellview_then_the_occurrence_below_it() {
        let mut state = DesignTestHost::default();
        assert_eq!(
            crumb_labels(&state),
            vec!["user".to_owned(), "top".to_owned(), "schematic".to_owned()],
            "the design root owns no path segment"
        );

        descended(&mut state.model, "XAFE", "afe_core");
        assert_eq!(
            crumb_labels(&state),
            vec![
                "user".to_owned(),
                "top".to_owned(),
                "XAFE \u{b7} afe_core".to_owned(),
                "schematic".to_owned(),
            ]
        );

        descended(&mut state.model, "XBIAS", "bias");
        assert_eq!(
            state.model.workspace.content.occurrence_path().to_string(),
            "/XAFE/XBIAS"
        );
        assert_eq!(
            crumb_labels(&state),
            vec![
                "user".to_owned(),
                "top".to_owned(),
                "XAFE \u{b7} afe_core".to_owned(),
                "XBIAS \u{b7} bias".to_owned(),
                "schematic".to_owned(),
            ]
        );
    }
}
