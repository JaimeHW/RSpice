//! Context docks for the clean-room workbench.

pub mod console;
pub mod drawers;
pub mod inspector;
pub mod navigator;

pub use inspector::validate_component_model_catalog_binding;

use egui::{Context, Frame, Id, Key, Panel, Response, containers::PanelState};

use crate::ui::tokens::Tokens;
use crate::workbench::framework::workbench_host::WorkbenchHost;
use crate::workbench::state::pane_focus::Pane;

use super::layout::LayoutSpec;

pub const NAVIGATOR_PANEL_ID: &str = "workbench.navigator";
pub const INSPECTOR_PANEL_ID: &str = "workbench.inspector";
pub const CONSOLE_PANEL_ID: &str = "workbench.console";

/// Keep egui's panel cache subordinate to the persisted workbench contract.
///
/// `Panel` remembers its last rectangle by id, including rectangles produced
/// solely by a viewport or breakpoint change. Responsive defaults and Reset
/// Layout must therefore clear a stale cached rectangle before the panel is
/// constructed. A genuinely dragged splitter is copied back to
/// [`WorkbenchSession`](super::state::WorkbenchSession) after painting and will
/// match the cache on the next frame.
pub fn synchronize_panel_memory(ctx: &Context, app: &impl WorkbenchHost, layout: LayoutSpec) {
    synchronize_panel_size(
        ctx,
        NAVIGATOR_PANEL_ID,
        layout.navigator_width,
        layout.navigator_resizable && app.workbench().navigator_width_custom,
        PanelDimension::Width,
    );
    synchronize_panel_size(
        ctx,
        INSPECTOR_PANEL_ID,
        layout.inspector_width,
        layout.inspector_resizable && app.workbench().inspector_width_custom,
        PanelDimension::Width,
    );
    synchronize_panel_size(
        ctx,
        CONSOLE_PANEL_ID,
        layout.console_height,
        layout.console_resizable,
        PanelDimension::Height,
    );
}

#[derive(Clone, Copy)]
enum PanelDimension {
    Width,
    Height,
}

fn synchronize_panel_size(
    ctx: &Context,
    panel_id: &'static str,
    authoritative_size: f32,
    retain_matching_cache: bool,
    dimension: PanelDimension,
) {
    let id = Id::new(panel_id);
    let cached_size = PanelState::load(ctx, id).map(|state| match dimension {
        PanelDimension::Width => state.outer_rect.width(),
        PanelDimension::Height => state.outer_rect.height(),
    });
    if panel_cache_is_stale(cached_size, authoritative_size, retain_matching_cache) {
        ctx.data_mut(|data| data.remove::<PanelState>(id));
    }
}

pub fn panel_cache_is_stale(
    cached_size: Option<f32>,
    authoritative_size: f32,
    retain_matching_cache: bool,
) -> bool {
    !retain_matching_cache
        || !cached_size.is_some_and(|cached| (cached - authoritative_size).abs() <= 0.5)
}

/// Show a dock's contents, then claim the whole dock for them.
///
/// egui stores a panel's rectangle as the rectangle its contents covered,
/// and along the panel's axis that is only as far as they drew. It reads the
/// rectangle back as the next frame's size, so a page shorter or narrower
/// than the dock would pull the dock back to the page the moment a drag let
/// go. Claiming the whole dock makes the stored rectangle, and the size
/// copied back while the splitter is dragged, the size the reader chose.
fn fill_dock<R>(ui: &mut egui::Ui, contents: impl FnOnce(&mut egui::Ui) -> R) -> R {
    let shown = contents(ui);
    ui.expand_to_include_rect(ui.max_rect());
    shown
}

fn splitter_is_dragged(ctx: &Context, panel_id: &'static str) -> bool {
    ctx.read_response(Id::new(panel_id).with("__resize"))
        .is_some_and(|response| response.dragged())
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SplitterKeyboardAction {
    Decrease,
    Increase,
    Reset,
}

fn splitter_response(ctx: &Context, panel_id: &'static str) -> Option<Response> {
    ctx.read_response(Id::new(panel_id).with("__resize"))
}

fn horizontal_splitter_action(
    ctx: &Context,
    response: &Response,
    increase_key: Key,
    decrease_key: Key,
) -> Option<SplitterKeyboardAction> {
    // egui's built-in panel separator deliberately uses `Sense::drag()`,
    // which is focusable but does not set the response's CLICKED flag. Read
    // the pointer's double-click cadence directly and scope it to the exact
    // separator rectangle so the mockup's reset gesture remains available
    // without replacing egui's mature drag handling.
    if ctx.input(|input| {
        input
            .pointer
            .interact_pos()
            .is_some_and(|position| response.rect.contains(position))
            && input
                .pointer
                .button_double_clicked(egui::PointerButton::Primary)
    }) {
        return Some(SplitterKeyboardAction::Reset);
    }
    if !response.has_focus() {
        return None;
    }
    ctx.input(|input| {
        if input.key_pressed(Key::Home) {
            Some(SplitterKeyboardAction::Reset)
        } else if input.key_pressed(increase_key) {
            Some(SplitterKeyboardAction::Increase)
        } else if input.key_pressed(decrease_key) {
            Some(SplitterKeyboardAction::Decrease)
        } else {
            None
        }
    })
}

fn vertical_splitter_action(ctx: &Context, response: &Response) -> Option<SplitterKeyboardAction> {
    horizontal_splitter_action(ctx, response, Key::ArrowUp, Key::ArrowDown)
}

pub fn apply_splitter_step(value: f32, action: SplitterKeyboardAction, step: f32) -> Option<f32> {
    match action {
        SplitterKeyboardAction::Decrease => Some(value - step),
        SplitterKeyboardAction::Increase => Some(value + step),
        SplitterKeyboardAction::Reset => None,
    }
}

/// Hold the resizable top or bottom panel `panel` that a surface splits
/// itself with at the `height` the surface keeps for it, as the docks hold
/// theirs: egui's remembered size gives way to it unless the two match.
pub fn hold_panel_height(ctx: &Context, panel: Id, height: f32) {
    let cached = PanelState::load(ctx, panel).map(|state| state.outer_rect.height());
    if panel_cache_is_stale(cached, height, true) {
        ctx.data_mut(|data| data.remove::<PanelState>(panel));
    }
}

/// The splitter under the resizable top panel `panel` that a surface splits
/// itself with, announced as a splitter named `label` at `height` within
/// `range` and keyed as the console's is: whether the reader drags it this
/// frame, and the step the up and down arrows, Home or a double click ask
/// of it.
pub fn surface_splitter(
    ctx: &Context,
    panel: Id,
    label: &'static str,
    height: f32,
    range: std::ops::RangeInclusive<f32>,
    step: f32,
) -> (bool, Option<SplitterKeyboardAction>) {
    let Some(response) = ctx.read_response(panel.with("__resize")) else {
        return (false, None);
    };
    expose_splitter_accessibility(
        ctx,
        &response,
        label,
        height,
        *range.start(),
        *range.end(),
        step,
    );
    (response.dragged(), vertical_splitter_action(ctx, &response))
}

/// The divider `response` under a list `height` tall, which a surface lays
/// over the rule between the list and what follows it: announced as a
/// splitter named `label` within `range`, with the step Down, Up, Home or a
/// double click ask of it. Down moves the divider down, which makes the
/// list taller.
pub fn divider_step(
    response: &Response,
    label: &str,
    height: f32,
    range: std::ops::RangeInclusive<f32>,
    step: f32,
) -> Option<SplitterKeyboardAction> {
    let ctx = &response.ctx;
    expose_splitter_accessibility(
        ctx,
        response,
        label,
        height,
        *range.start(),
        *range.end(),
        step,
    );
    let action = horizontal_splitter_action(ctx, response, Key::ArrowDown, Key::ArrowUp);
    if action.is_some() && response.has_focus() {
        // egui has read the same arrow as a move to the widget beside it.
        ctx.memory_mut(|memory| memory.move_focus(egui::FocusDirection::None));
    }
    action
}

fn expose_splitter_accessibility(
    ctx: &Context,
    response: &Response,
    label: &str,
    value: f32,
    minimum: f32,
    maximum: f32,
    step: f32,
) {
    ctx.accesskit_node_builder(response.id, |node| {
        node.set_role(egui::accesskit::Role::Splitter);
        node.set_label(label);
        node.set_numeric_value(f64::from(value));
        node.set_min_numeric_value(f64::from(minimum));
        node.set_max_numeric_value(f64::from(maximum));
        node.set_numeric_value_step(f64::from(step));
    });
}

pub fn show_navigator(root: &mut egui::Ui, app: &mut impl WorkbenchHost, layout: LayoutSpec) {
    let ctx = root.ctx().clone();
    let ctx = &ctx;
    let t = Tokens::get(ctx);
    let panel = Panel::left(NAVIGATOR_PANEL_ID)
        .frame(Frame::new().fill(t.color.bg_panel))
        .show_separator_line(true);
    let panel = if layout.navigator_resizable {
        panel
            .default_size(layout.navigator_width)
            .size_range(layout.navigator_min_width..=layout.navigator_max_width)
            .resizable(true)
    } else {
        panel.exact_size(layout.navigator_width).resizable(false)
    };
    let shown = panel.show(root, |ui| {
        fill_dock(ui, |ui| {
            navigator::show(ui, app, layout.document_bar_height)
        })
    });
    if layout.navigator_resizable && splitter_is_dragged(ctx, NAVIGATOR_PANEL_ID) {
        let actual = shown.response.rect.width();
        app.workbench_mut().navigator_width =
            actual.clamp(layout.navigator_min_width, layout.navigator_max_width);
        app.workbench_mut().navigator_width_custom = true;
    }
    if layout.navigator_resizable
        && let Some(response) = splitter_response(ctx, NAVIGATOR_PANEL_ID)
    {
        // The splitter reports and moves the dock that is on screen, which is
        // the persisted width clamped into the resolved class range.
        expose_splitter_accessibility(
            ctx,
            &response,
            "Resize workspace navigator",
            layout.navigator_width,
            layout.navigator_min_width,
            layout.navigator_max_width,
            12.0,
        );
        if let Some(action) =
            horizontal_splitter_action(ctx, &response, Key::ArrowRight, Key::ArrowLeft)
        {
            if let Some(width) = apply_splitter_step(layout.navigator_width, action, 12.0) {
                app.workbench_mut().navigator_width =
                    width.clamp(layout.navigator_min_width, layout.navigator_max_width);
                app.workbench_mut().navigator_width_custom = true;
            } else {
                app.workbench_mut().navigator_width = layout.navigator_reset_width;
                app.workbench_mut().navigator_width_custom = false;
            }
            ctx.request_repaint();
        }
    }
    app.workbench_mut()
        .pane_focus
        .record(ctx, Pane::Navigator, &shown.response);
    ctx.accesskit_node_builder(shown.response.id, |node| {
        node.set_role(egui::accesskit::Role::Complementary);
        node.set_label("Workspace navigator");
    });
}

pub fn show_inspector(root: &mut egui::Ui, app: &mut impl WorkbenchHost, layout: LayoutSpec) {
    let ctx = root.ctx().clone();
    let ctx = &ctx;
    let t = Tokens::get(ctx);
    let panel = Panel::right(INSPECTOR_PANEL_ID)
        .frame(Frame::new().fill(t.color.bg_panel))
        .show_separator_line(true);
    let panel = if layout.inspector_resizable {
        panel
            .default_size(layout.inspector_width)
            .size_range(layout.inspector_min_width..=layout.inspector_max_width)
            .resizable(true)
    } else {
        // Responsive/touch projections own an exact dock width. Letting an
        // inspector child raise egui's non-resizable default would shift the
        // canvas and adjacent controls as selection content changes.
        panel.exact_size(layout.inspector_width).resizable(false)
    };
    let shown = panel.show(root, |ui| {
        fill_dock(ui, |ui| {
            inspector::show(ui, app, layout.document_bar_height)
        })
    });
    if layout.inspector_resizable && splitter_is_dragged(ctx, INSPECTOR_PANEL_ID) {
        let actual = shown.response.rect.width();
        app.workbench_mut().inspector_width =
            actual.clamp(layout.inspector_min_width, layout.inspector_max_width);
        app.workbench_mut().inspector_width_custom = true;
    }
    if layout.inspector_resizable
        && let Some(response) = splitter_response(ctx, INSPECTOR_PANEL_ID)
    {
        expose_splitter_accessibility(
            ctx,
            &response,
            "Resize inspector",
            layout.inspector_width,
            layout.inspector_min_width,
            layout.inspector_max_width,
            12.0,
        );
        // The inspector is attached to the right edge, so moving its splitter
        // left increases the panel and moving it right decreases it.
        if let Some(action) =
            horizontal_splitter_action(ctx, &response, Key::ArrowLeft, Key::ArrowRight)
        {
            if let Some(width) = apply_splitter_step(layout.inspector_width, action, 12.0) {
                app.workbench_mut().inspector_width =
                    width.clamp(layout.inspector_min_width, layout.inspector_max_width);
                app.workbench_mut().inspector_width_custom = true;
            } else {
                app.workbench_mut().inspector_width = layout.inspector_reset_width;
                app.workbench_mut().inspector_width_custom = false;
            }
            ctx.request_repaint();
        }
    }
    app.workbench_mut()
        .pane_focus
        .record(ctx, Pane::Inspector, &shown.response);
    ctx.accesskit_node_builder(shown.response.id, |node| {
        node.set_role(egui::accesskit::Role::Complementary);
        node.set_label("Inspector");
    });
}

pub fn show_console(root: &mut egui::Ui, app: &mut impl WorkbenchHost, layout: LayoutSpec) {
    let ctx = root.ctx().clone();
    let ctx = &ctx;
    if !layout.show_console_strip {
        return;
    }
    // A phone opens on its page with the dock as its strip, whatever a wider
    // window or the session it came from left open; the sheet rises when the
    // reader asks for it here.
    let phone_key = Id::new(CONSOLE_PANEL_ID).with("phone");
    let was_phone = ctx.data_mut(|data| data.get_temp::<bool>(phone_key));
    ctx.data_mut(|data| data.insert_temp(phone_key, layout.compact_shell));
    let layout = if layout.compact_shell && layout.show_console_body && was_phone != Some(true) {
        app.workbench_mut().console_visible = false;
        app.workbench_mut().console_maximized = false;
        LayoutSpec {
            show_console_body: false,
            ..layout
        }
    } else {
        layout
    };
    // On a phone the open dock is a sheet over the page, not a split of it:
    // the page keeps everything above the strip.
    let sheet = layout.compact_shell && layout.show_console_body;
    let t = Tokens::get(ctx);
    let panel = Panel::bottom(CONSOLE_PANEL_ID)
        .default_size(layout.console_height)
        .frame(Frame::new().fill(t.color.bg_panel))
        .show_separator_line(true);
    let panel = if layout.console_resizable {
        panel
            .size_range(layout.console_min_height..=layout.console_max_height)
            .resizable(true)
    } else if sheet {
        panel
            .exact_size(console::CONSOLE_HEADER_HEIGHT)
            .resizable(false)
    } else {
        // Collapsed, touch, and maximized compositions are exact mockup rows;
        // no previously dragged desktop height may leak into them.
        panel.exact_size(layout.console_height).resizable(false)
    };
    let shown = panel.show(root, |ui| {
        fill_dock(ui, |ui| {
            if !sheet {
                console::show(ui, app, layout);
            }
        })
    });
    let dock = if sheet {
        show_console_sheet(ctx, app, layout, shown.response.rect)
    } else {
        shown.response.clone()
    };
    app.workbench_mut()
        .pane_focus
        .record(ctx, Pane::BottomDock, &dock);
    // The splitter sets the height of the page the dock shows: the Plot
    // page's own, or the dock's.
    if layout.console_resizable && splitter_is_dragged(ctx, CONSOLE_PANEL_ID) {
        let height = shown
            .response
            .rect
            .height()
            .clamp(layout.console_min_height, layout.console_max_height);
        app.workbench_mut().set_dock_height(Some(height));
    }
    if layout.console_resizable
        && let Some(response) = splitter_response(ctx, CONSOLE_PANEL_ID)
    {
        expose_splitter_accessibility(
            ctx,
            &response,
            "Resize console and diagnostics",
            layout.console_height,
            layout.console_min_height,
            layout.console_max_height,
            16.0,
        );
        if let Some(action) = vertical_splitter_action(ctx, &response) {
            let height = apply_splitter_step(layout.console_height, action, 16.0)
                .map(|height| height.clamp(layout.console_min_height, layout.console_max_height));
            app.workbench_mut().set_dock_height(height);
            app.workbench_mut().console_maximized = false;
            app.workbench_mut().console_visible = true;
            ctx.request_repaint();
        }
    }
    ctx.accesskit_node_builder(dock.id, |node| {
        node.set_role(egui::accesskit::Role::Region);
        node.set_label("Console and diagnostics");
    });
}

/// Claim the dock's splitter over the page, once the page has drawn.
///
/// egui registers a panel's splitter before the central panel, so the page
/// lies on top of the half of the splitter's grab band that reaches over it:
/// the schematic canvas took a press there for its own, and the dock never
/// moved. Drawn last, this band takes the press wherever the splitter's
/// does, and moves the dock as the splitter's drag does, with the
/// splitter's own cursor and highlighted line.
pub fn claim_console_splitter(
    root: &mut egui::Ui,
    app: &mut impl WorkbenchHost,
    layout: LayoutSpec,
) {
    if !layout.console_resizable {
        return;
    }
    let ctx = root.ctx().clone();
    let (Some(splitter), Some(dock)) = (
        splitter_response(&ctx, CONSOLE_PANEL_ID),
        PanelState::load(&ctx, Id::new(CONSOLE_PANEL_ID)),
    ) else {
        return;
    };
    let band = root.interact(
        splitter.rect,
        Id::new(CONSOLE_PANEL_ID).with("splitter-band"),
        egui::Sense::drag(),
    );
    if !(band.hovered() || band.dragged()) {
        return;
    }
    ctx.set_cursor_icon(egui::CursorIcon::ResizeVertical);
    let stroke = if band.dragged() {
        root.visuals().widgets.active.fg_stroke
    } else {
        root.visuals().widgets.hovered.fg_stroke
    };
    let top = dock.outer_rect.top();
    root.painter()
        .hline(dock.outer_rect.x_range(), top - 0.5 * stroke.width, stroke);
    if band.dragged()
        && let Some(pointer) = band.interact_pointer_pos()
    {
        let height = (dock.outer_rect.bottom() - pointer.y)
            .clamp(layout.console_min_height, layout.console_max_height);
        app.workbench_mut().set_dock_height(Some(height));
        ctx.request_repaint();
    }
}

/// The grab band at the top of a phone's console sheet.
const SHEET_HANDLE_BAND: f32 = 20.0;
/// How far the grab band is pulled down before the sheet closes.
const SHEET_CLOSE_PULL: f32 = 48.0;

/// The open dock on a phone: a sheet rising over the page from the foot of
/// `strip`, the row the collapsed dock takes, to the touch composition's
/// height. A grab band tops it: pulled down, or pressed, it closes the sheet,
/// as the strip's chevron does.
fn show_console_sheet(
    ctx: &Context,
    app: &mut impl WorkbenchHost,
    layout: LayoutSpec,
    strip: egui::Rect,
) -> Response {
    let t = Tokens::get(ctx);
    let rect = egui::Rect::from_min_max(
        egui::pos2(strip.left(), strip.bottom() - layout.console_height),
        strip.max,
    );
    egui::Area::new(Id::new(CONSOLE_PANEL_ID).with("sheet"))
        .order(egui::Order::Middle)
        .fixed_pos(rect.min)
        .constrain(false)
        .show(ctx, |ui| {
            ui.set_min_size(rect.size());
            ui.set_max_size(rect.size());
            ui.spacing_mut().item_spacing = egui::Vec2::ZERO;
            ui.painter().rect_filled(rect, 0.0, t.color.bg_panel);
            ui.painter().hline(
                rect.x_range(),
                rect.top() + 0.5,
                egui::Stroke::new(1.0, t.color.border),
            );
            let (band, grab) = ui.allocate_exact_size(
                egui::vec2(rect.width(), SHEET_HANDLE_BAND),
                egui::Sense::click_and_drag(),
            );
            grab.widget_info(|| {
                egui::WidgetInfo::labeled(egui::WidgetType::Button, true, "Close console")
            });
            let handle = egui::Rect::from_center_size(band.center(), egui::vec2(36.0, 4.0));
            let handle_color = if grab.hovered() || grab.dragged() {
                t.color.text_dim
            } else {
                t.color.border_strong
            };
            ui.painter().rect_filled(handle, 2.0, handle_color);
            crate::ui::theme::paint_focus_ring(ui, &grab, band);
            let pulled = grab.drag_stopped()
                && ctx.input(|input| {
                    input
                        .pointer
                        .press_origin()
                        .zip(input.pointer.interact_pos())
                        .is_some_and(|(from, to)| to.y - from.y >= SHEET_CLOSE_PULL)
                });
            if grab.clicked() || pulled {
                app.workbench_mut().console_visible = false;
                ctx.request_repaint();
            }
            console::show(ui, app, layout);
            ui.expand_to_include_rect(rect);
        })
        .response
}

pub fn show_drawers(root: &mut egui::Ui, app: &mut impl WorkbenchHost, layout: LayoutSpec) {
    let ctx = root.ctx().clone();
    let ctx = &ctx;
    drawers::show(ctx, app, layout);
}
