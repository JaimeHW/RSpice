//! Workspace-aware navigation tree.

pub mod rail;

use egui::{Align, Key, Modifiers, Response, ScrollArea, Ui};

use crate::ui::theme::{self, FontWeight};
use crate::ui::tokens::{self, Tokens};
use crate::workbench::framework::command_registry::CommandAvailability;
use crate::workbench::framework::host::Point;
use crate::workbench::framework::requests::{FocusNavigatorSearch, Outbox, Request};
use crate::workbench::framework::workbench_host::WorkbenchHost;

use super::super::state::Workspace;
use crate::ui::panels::WorkbenchIcon;
use crate::ui::widgets::{FILTER_CLEAR_INSET, filter_field_clear};

pub const PANEL_SEARCH_MARGIN_X: f32 = 8.0;
/// The air between a search field and the control set beside it.
const PANEL_SEARCH_BESIDE_GAP: f32 = 6.0;
pub const SCHEMATIC_NAV_ROW_HEIGHT: f32 = 24.0;
pub const SCHEMATIC_NAV_LABEL_SIZE: f32 = tokens::FS_1;
pub const SCHEMATIC_NAV_META_SIZE: f32 = 10.0;
pub const EMPTY_HINT_PADDING_X: i8 = 12;
pub const EMPTY_HINT_PADDING_Y: i8 = 20;
/// A Verify navigator row's height on a desktop: one line, as tall as the
/// Simulate navigator's rows.
pub const FLOW_ROW_HEIGHT: f32 = 28.0;
pub const FLOW_TEXT_LEFT: f32 = 35.0;
pub const NETLIST_OUTLINE_ROW_HEIGHT: f32 = 22.0;
pub const NETLIST_OUTLINE_TOUCH_ROW_HEIGHT: f32 = 44.0;
pub const NETLIST_OUTLINE_ICON_SIZE: f32 = 14.0;
pub const NETLIST_OUTLINE_PADDING_X: f32 = 9.0;
pub const NETLIST_OUTLINE_ICON_GAP: f32 = 7.0;

pub fn panel_search_field_width(available_width: f32) -> f32 {
    (available_width - PANEL_SEARCH_MARGIN_X * 2.0).max(1.0)
}

pub fn muted(ui: &mut Ui, text: &str) {
    let t = Tokens::get(ui.ctx());
    egui::Frame::new()
        .inner_margin(egui::Margin {
            left: EMPTY_HINT_PADDING_X,
            right: EMPTY_HINT_PADDING_X,
            top: EMPTY_HINT_PADDING_Y,
            bottom: EMPTY_HINT_PADDING_Y,
        })
        .show(ui, |ui| {
            ui.set_width(ui.available_width().max(1.0));
            ui.add(
                egui::Label::new(
                    egui::RichText::new(text)
                        .font(theme::sans(tokens::FS_0, FontWeight::Regular))
                        .color(t.color.text_faint),
                )
                .wrap()
                .halign(Align::Center),
            );
        });
}

/// `header_height` is the document bar's height, so the dock's header and
/// the bar across the document beside it are one row.
pub fn show(ui: &mut Ui, app: &mut impl WorkbenchHost, header_height: f32) {
    ui.spacing_mut().item_spacing.y = 0.0;
    let workspace = app.workbench().workspace;
    let section = app.navigator_section(workspace);
    // Canonical navigator order: header, search, then the workspace's own
    // navigator, which may lead with tabs of its own.
    header(ui, app, header_height);
    if section.container_draws_search {
        workspace_search(ui, app, workspace, &section.placeholder);
    }
    if let Some(requires_scroll) = section.pins_scroll_bar {
        // The salt the verification flows, the one section that scrolls,
        // have always been scrolled under.
        let scroll_bar_visibility = if requires_scroll(ui.available_height()) {
            egui::scroll_area::ScrollBarVisibility::AlwaysVisible
        } else {
            egui::scroll_area::ScrollBarVisibility::VisibleWhenNeeded
        };
        ScrollArea::vertical()
            .id_salt("workbench.verify.navigator")
            .auto_shrink([false, false])
            .scroll_bar_visibility(scroll_bar_visibility)
            .show(ui, |ui| {
                ui.set_width(ui.available_width());
                app.contribute(Point::Navigator(workspace), ui);
            });
    } else {
        app.contribute(Point::Navigator(workspace), ui);
    }
}

pub fn header(ui: &mut Ui, app: &mut impl WorkbenchHost, height: f32) {
    let t = Tokens::get(ui.ctx());
    let (rect, response) = ui.allocate_exact_size(
        egui::vec2(ui.available_width(), height),
        egui::Sense::hover(),
    );
    // The rule is the band's last row of pixels, as the document bar draws
    // its own, so the two rules are one line.
    ui.painter().hline(
        rect.x_range(),
        rect.bottom() - 0.5,
        egui::Stroke::new(1.0, t.color.border),
    );
    let section = app.navigator_section(app.workbench().workspace);
    let title: &str = &section.title;
    let spoken = section
        .count
        .as_ref()
        .map_or_else(|| title.to_owned(), |count| format!("{title}, {count}"));
    response.widget_info(|| {
        egui::WidgetInfo::labeled(egui::WidgetType::Label, ui.is_enabled(), &spoken)
    });
    ui.ctx().accesskit_node_builder(response.id, |node| {
        node.set_role(egui::accesskit::Role::Heading);
        node.set_label(spoken.as_str());
        node.set_level(2);
    });
    let size = if app.workbench().workspace == Workspace::Design {
        tokens::FS_2
    } else {
        tokens::FS_0
    };
    let left = rect.left() + rspice_ui_kit::panels::PANEL_INSET;
    let drawn = ui.painter().text(
        egui::pos2(left, rect.center().y),
        egui::Align2::LEFT_CENTER,
        title,
        theme::sans(size, FontWeight::SemiBold),
        t.color.text,
    );
    if let Some(count) = &section.count {
        ui.painter().text(
            egui::pos2(drawn.right() + HEADER_COUNT_GAP, rect.center().y),
            egui::Align2::LEFT_CENTER,
            count,
            theme::mono(tokens::FS_0, FontWeight::Regular),
            t.color.text_faint,
        );
    }
    if let Some(action) = section.action {
        // Square, as tall as a compact button, centred on what stands
        // above the band's rule and ending on the inset.
        let side = rspice_ui_kit::widgets::compact_height(&t.metrics);
        let top = (rect.top() + (rect.height() - 1.0 - side) * 0.5).round();
        let right = rect.right() - rspice_ui_kit::panels::PANEL_INSET;
        let button =
            egui::Rect::from_min_size(egui::pos2(right - side, top), egui::vec2(side, side));
        let availability = app.availability(action.command);
        let reason = match availability {
            CommandAvailability::Disabled(reason) => Some(reason),
            CommandAvailability::Available | CommandAvailability::Hidden => None,
        };
        if availability != CommandAvailability::Hidden {
            let pressed = rspice_ui_kit::panels::bordered_icon_button(
                ui,
                button,
                ui.id().with(("navigator-header-action", action.label)),
                rspice_ui_kit::panels::PropertyRowAction {
                    icon: action.icon,
                    label: action.label,
                    enabled: availability.is_available(),
                    disabled_reason: reason,
                },
            )
            .clicked();
            if pressed {
                app.execute(action.command);
            }
        }
    }
}

/// From a navigator heading to the count after it.
const HEADER_COUNT_GAP: f32 = 6.0;

fn workspace_search(
    ui: &mut Ui,
    app: &mut impl WorkbenchHost,
    workspace: Workspace,
    placeholder: &str,
) -> bool {
    let mut focus =
        search_focus_requested::<FocusNavigatorSearch>(ui, &mut app.workbench_mut().outbox);
    panel_search(
        ui,
        app.workbench_mut().navigator_trees.filter_mut(workspace),
        "workbench.navigator.filter",
        placeholder,
        &mut focus,
    )
}

/// Take `R`, the request to focus a search field this pass draws, when the
/// field can take the focus. A drawer first measures an invisible pass; the
/// request waits for the visible one.
pub fn search_focus_requested<R: Request>(ui: &Ui, outbox: &mut Outbox) -> bool {
    ui.is_visible() && outbox.take::<R>().is_some()
}

/// The panel's filter field: the query, the control that empties it, and the
/// two keys a filter standing above a list owes its reader.
///
/// Returns whether Down was pressed in the field — the reader stepping out of
/// the query and into the rows it narrowed. The field consumes that press
/// itself, because only the field knows it had the focus; where it lands is
/// the rail's answer, not this function's.
///
/// Escape empties the field. egui surrenders the focus of a text field on
/// Escape on its own, so the pair is one gesture: the query goes and the
/// keyboard comes back out. An already-empty field keeps its hands off the
/// press, so Escape goes on meaning "put the tool away" everywhere else.
pub fn panel_search(
    ui: &mut Ui,
    query: &mut String,
    id: &'static str,
    placeholder: &str,
    focus_pending: &mut bool,
) -> bool {
    panel_search_keys(ui, query, id, placeholder, focus_pending).rows
}

/// The keys a filter field handed on this pass.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct PanelSearchKeys {
    /// Down was pressed in the field: the reader steps into the rows.
    pub rows: bool,
    /// Enter was pressed in the field: the reader takes its best answer.
    pub submitted: bool,
}

/// [`panel_search`], for a list whose best answer Enter takes.
pub fn panel_search_keys(
    ui: &mut Ui,
    query: &mut String,
    id: &'static str,
    placeholder: &str,
    focus_pending: &mut bool,
) -> PanelSearchKeys {
    panel_search_keys_beside(ui, query, id, placeholder, focus_pending, 0.0, |_| {})
}

/// [`panel_search_keys`] with `beside`, a control `beside_width` wide, set
/// at the field's right end and the field's height: the scope a search
/// narrows by, in the search's own row, as Virtuoso's navigator sets its
/// filter beside its search. A width of zero sets nothing beside the field.
pub fn panel_search_keys_beside(
    ui: &mut Ui,
    query: &mut String,
    id: &'static str,
    placeholder: &str,
    focus_pending: &mut bool,
    beside_width: f32,
    beside: impl FnOnce(&mut Ui),
) -> PanelSearchKeys {
    let t = Tokens::get(ui.ctx());
    let beside_room = if beside_width > 0.0 {
        beside_width + PANEL_SEARCH_BESIDE_GAP
    } else {
        0.0
    };
    let field_width = (panel_search_field_width(ui.available_width()) - beside_room).max(1.0);
    let mut keys = PanelSearchKeys::default();
    ui.add_space(8.0);
    ui.horizontal(|ui| {
        ui.spacing_mut().item_spacing.x = 0.0;
        ui.add_space(PANEL_SEARCH_MARGIN_X);
        // The clear control lives inside the field's own right inset, so the
        // text column gives way to it rather than running underneath it.
        let clearable = !query.is_empty();
        let field_id = ui.make_persistent_id(id);
        // A drawer first measures an invisible area. Retain its focus request
        // until the field can receive input, then focus before processing text.
        if ui.is_visible() && std::mem::take(focus_pending) {
            ui.memory_mut(|memory| memory.request_focus(field_id));
        }
        let response = ui.add_sized(
            [field_width, t.metrics.ctl_h],
            egui::TextEdit::singleline(query)
                .id(field_id)
                .hint_text(placeholder)
                .font(theme::field_sans())
                .margin(egui::Margin {
                    left: 29,
                    right: if clearable { FILTER_CLEAR_INSET } else { 8 },
                    top: 5,
                    bottom: 5,
                }),
        );
        ui.ctx().accesskit_node_builder(response.id, |node| {
            node.set_label(placeholder);
            node.set_description("Filter the current navigator contents");
        });
        WorkbenchIcon::Search.paint(
            ui.painter(),
            egui::Rect::from_center_size(
                egui::pos2(response.rect.left() + 15.0, response.rect.center().y),
                egui::vec2(16.0, 16.0),
            ),
            t.color.text_faint,
        );
        filter_field_clear(ui, &response, query);
        keys.rows = response.has_focus()
            && ui.input_mut(|input| input.consume_key(Modifiers::NONE, Key::ArrowDown));
        // A single-line field gives up the focus on the Enter it reads.
        keys.submitted = response.lost_focus()
            && !query.is_empty()
            && ui.input(|input| input.key_pressed(Key::Enter));
        if beside_width > 0.0 {
            ui.add_space(PANEL_SEARCH_BESIDE_GAP);
            ui.allocate_ui_with_layout(
                egui::vec2(beside_width, t.metrics.ctl_h),
                egui::Layout::left_to_right(egui::Align::Center),
                beside,
            );
        }
    });
    ui.add_space(8.0);
    keys
}

/// Whether one line of the simulation rail survives the navigator's filter.
///
/// `query` arrives trimmed and lower-cased from the panel's own field. An
/// empty one keeps everything and allocates nothing, which is the path the
/// rail takes on nearly every frame; only a reader who is actually filtering
/// pays for the comparison.
///
/// The rail used to spend the query on the nine route rows and nothing else,
/// so a search for a corner name hid every page and left the Run set axes
/// sitting under it, unfiltered and unrelated to what had been typed.
pub fn nav_matches(query: &str, text: &str) -> bool {
    query.is_empty() || text.to_lowercase().contains(query)
}

/// Thousands-grouped sample count. A six-figure retained length is read as a
/// magnitude, not parsed digit by digit.
pub fn grouped_count(value: usize) -> String {
    let digits = value.to_string();
    let mut grouped = String::with_capacity(digits.len() + digits.len() / 3);
    for (index, digit) in digits.chars().enumerate() {
        if index > 0 && (digits.len() - index).is_multiple_of(3) {
            grouped.push(',');
        }
        grouped.push(digit);
    }
    grouped
}

/// A row's context menu, answered by the pointer and the keyboard alike:
/// Shift+F10 or the Menu key on the focused row opens it. Returns the popup
/// and whether the keyboard opened it this frame.
///
/// A context menu sits at the pointer position it was opened at. A menu
/// raised from the keyboard has no such position, and a popup anchored to a
/// position it does not have draws nothing at all — so anchor that one to
/// the row instead, on every frame it stays open rather than only on the
/// frame that opened it.
pub fn row_context_menu(response: &egui::Response) -> (crate::ui::widgets::MenuPopup<'_>, bool) {
    let keyboard_open = response.has_focus()
        && (response
            .ctx
            .input_mut(|input| input.consume_key(egui::Modifiers::SHIFT, egui::Key::F10))
            || rspice_ui_kit::input::menu_key_pressed(&response.ctx));
    let popup_id = egui::Popup::default_response_id(response);
    let mut popup = crate::ui::widgets::context_menu_popup(response).id(popup_id);
    if keyboard_open {
        popup = popup.open_memory(Some(egui::SetOpenCommand::Bool(true)));
    }
    if egui::Popup::position_of_id(&response.ctx, popup_id).is_none() {
        popup = popup.anchor(response);
    }
    (popup, keyboard_open)
}

pub fn nav_row_indented_styled(
    ui: &mut Ui,
    icon: WorkbenchIcon,
    label: &str,
    selected: bool,
    meta: Option<&str>,
    level: usize,
    mono: bool,
) -> Response {
    let t = Tokens::get(ui.ctx());
    nav_row_indented_styled_with_metrics(
        ui,
        icon,
        label,
        selected,
        meta,
        level,
        mono,
        t.metrics.row_h,
        tokens::FS_0,
        tokens::FS_0,
        false,
        false,
        egui::Sense::click(),
    )
}

pub fn nav_row_indented_styled_with_metrics(
    ui: &mut Ui,
    icon: WorkbenchIcon,
    label: &str,
    selected: bool,
    meta: Option<&str>,
    level: usize,
    mono: bool,
    height: f32,
    label_size: f32,
    meta_size: f32,
    expanded: bool,
    child_guide: bool,
    sense: egui::Sense,
) -> Response {
    nav_row_fitted(
        ui,
        icon,
        label,
        selected,
        meta,
        None,
        level,
        mono,
        height,
        label_size,
        meta_size,
        expanded,
        child_guide,
        sense,
    )
}

/// How a row's meta is fitted to the room the row leaves it: the meta, the
/// font it is drawn in, and that room give what the row shows.
pub type MetaFit<'a> = &'a dyn Fn(&Ui, &egui::FontId, f32) -> String;

/// [`nav_row_indented_styled_with_metrics`] whose meta `fit`, where given,
/// fits to the room in place of cutting it at its end.
fn nav_row_fitted(
    ui: &mut Ui,
    icon: WorkbenchIcon,
    label: &str,
    selected: bool,
    meta: Option<&str>,
    fit: Option<MetaFit<'_>>,
    level: usize,
    mono: bool,
    height: f32,
    label_size: f32,
    meta_size: f32,
    expanded: bool,
    child_guide: bool,
    sense: egui::Sense,
) -> Response {
    let t = Tokens::get(ui.ctx());
    let (rect, response) = ui.allocate_exact_size(egui::vec2(ui.available_width(), height), sense);
    // The meta column is half of what the row says. `bridge_drive  SIN · r1`
    // states a family and a revision, `Libraries` rows state their cell count
    // and whether they are writable, and a name built from the label alone
    // hands a screen reader the half that is not the answer. Same shape as
    // `ui::widgets::tree`, which is where the label-comma-meta spelling the
    // rest of the product announces comes from.
    let announced = meta.map_or_else(|| label.to_owned(), |meta| format!("{label}, {meta}"));
    response.widget_info(|| {
        egui::WidgetInfo::selected(
            egui::WidgetType::SelectableLabel,
            ui.is_enabled(),
            selected,
            &announced,
        )
    });
    if selected || response.hovered() {
        ui.painter().rect_filled(
            rect,
            0.0,
            if selected {
                t.color.accent_dim
            } else {
                t.color.bg_hover
            },
        );
    }
    if selected {
        ui.painter().rect_filled(
            egui::Rect::from_min_max(
                rect.left_top(),
                egui::pos2(rect.left() + 2.0, rect.bottom()),
            ),
            0.0,
            t.color.accent,
        );
    }
    let schematic_metrics = (height - SCHEMATIC_NAV_ROW_HEIGHT).abs() <= f32::EPSILON
        && (label_size - SCHEMATIC_NAV_LABEL_SIZE).abs() <= f32::EPSILON;
    let child_offset = if child_guide { 19.0 } else { 0.0 };
    if child_guide {
        ui.painter().vline(
            rect.left() + 19.0,
            rect.y_range(),
            egui::Stroke::new(1.0, t.color.border),
        );
    }
    // `.nav-children` owns its 19 px hierarchy offset; its rows reset their
    // own padding to the root-row contract instead of accumulating levels.
    let indent = if child_guide {
        0.0
    } else {
        14.0 * level as f32
    };
    if expanded {
        WorkbenchIcon::ChevronDown.paint(
            ui.painter(),
            egui::Rect::from_center_size(
                egui::pos2(
                    rect.left()
                        + child_offset
                        + if schematic_metrics { 14.0 } else { 12.0 }
                        + indent,
                    rect.center().y,
                ),
                egui::vec2(9.0, 9.0),
            ),
            t.color.text_faint,
        );
    }
    icon.paint(
        ui.painter(),
        egui::Rect::from_center_size(
            egui::pos2(
                rect.left() + child_offset + if schematic_metrics { 33.5 } else { 31.0 } + indent,
                rect.center().y,
            ),
            egui::vec2(15.0, 15.0),
        ),
        if selected {
            t.color.text
        } else {
            t.color.text_dim
        },
    );
    let label_left =
        rect.left() + child_offset + if schematic_metrics { 47.0 } else { 45.0 } + indent;
    let label_font = if mono {
        theme::mono(label_size, FontWeight::Regular)
    } else {
        theme::sans(label_size, FontWeight::Regular)
    };
    let meta_font = theme::mono(meta_size, FontWeight::Regular);
    let width_of = |text: &str, font: &egui::FontId| {
        let galley = ui
            .painter()
            .layout_no_wrap(text.to_owned(), font.clone(), t.color.text);
        galley.size().x
    };
    // The name keeps the width it needs and the meta takes what is left,
    // never less than two fifths of the row: a meta too long for that ends
    // in an ellipsis instead of running over the name.
    let room = (rect.right() - 8.0 - label_left).max(0.0);
    let meta = meta.map(|meta| {
        let left = room - 6.0 - width_of(label, &label_font);
        let room = left.max(room * 0.4);
        match fit {
            Some(fit) => fit(ui, &meta_font, room),
            None => crate::ui::panels::elide_text(ui, meta, &meta_font, room),
        }
    });
    let meta = meta.as_deref();
    let meta_width = meta.map_or(0.0, |meta| width_of(meta, &meta_font));
    let label_right = if meta.is_some() {
        rect.right() - 14.0 - meta_width
    } else {
        rect.right() - 8.0
    };
    // A name too long for the row ends in an ellipsis, so a cut name never
    // reads as a whole one; the announcement above keeps it whole.
    let shown =
        crate::ui::panels::elide_text(ui, label, &label_font, (label_right - label_left).max(0.0));
    ui.painter().text(
        egui::pos2(label_left, rect.center().y),
        egui::Align2::LEFT_CENTER,
        shown,
        label_font,
        if selected {
            t.color.text
        } else {
            t.color.text_dim
        },
    );
    if let Some(meta) = meta {
        ui.painter().text(
            egui::pos2(rect.right() - 8.0, rect.center().y),
            egui::Align2::RIGHT_CENTER,
            meta,
            meta_font,
            t.color.text_faint,
        );
    }
    theme::paint_focus_ring(ui, &response, rect);
    response
}

/// A navigator row that states, in the row's own place, why a section is
/// empty — a filtered-out list and an empty design must never look alike.
pub fn empty_navigator_row(ui: &mut Ui, message: &str) {
    let t = Tokens::get(ui.ctx());
    let (rect, response) = ui.allocate_exact_size(
        egui::vec2(ui.available_width().max(1.0), t.metrics.row_h.max(29.0)),
        egui::Sense::hover(),
    );
    ui.painter().text(
        egui::pos2(rect.left() + 10.0, rect.center().y),
        egui::Align2::LEFT_CENTER,
        message,
        theme::sans(tokens::FS_0, FontWeight::Regular),
        t.color.text_dim,
    );
    response.widget_info(|| {
        egui::WidgetInfo::labeled(egui::WidgetType::Label, ui.is_enabled(), message)
    });
}

pub fn nav_row(
    ui: &mut Ui,
    icon: WorkbenchIcon,
    label: &str,
    selected: bool,
    meta: Option<&str>,
) -> bool {
    nav_row_response(ui, icon, label, selected, meta).clicked()
}

pub fn nav_row_response(
    ui: &mut Ui,
    icon: WorkbenchIcon,
    label: &str,
    selected: bool,
    meta: Option<&str>,
) -> Response {
    nav_row_indented_response(ui, icon, label, selected, meta, 0)
}

pub fn nav_row_indented_response(
    ui: &mut Ui,
    icon: WorkbenchIcon,
    label: &str,
    selected: bool,
    meta: Option<&str>,
    level: usize,
) -> Response {
    let response = nav_row_indented_styled(ui, icon, label, selected, meta, level, false);
    rail::row(ui, &response, level + 1, None);
    response
}

pub fn schematic_nav_row_indented_response(
    ui: &mut Ui,
    icon: WorkbenchIcon,
    label: &str,
    selected: bool,
    meta: Option<&str>,
    level: usize,
    mono: bool,
    expanded: bool,
    child_guide: bool,
) -> Response {
    let response = nav_row_indented_styled_with_metrics(
        ui,
        icon,
        label,
        selected,
        meta,
        level,
        mono,
        SCHEMATIC_NAV_ROW_HEIGHT,
        SCHEMATIC_NAV_LABEL_SIZE,
        SCHEMATIC_NAV_META_SIZE,
        expanded,
        child_guide,
        // accessibility-pointer-shim: the sense is forwarded to
        // `nav_row_indented_styled_with_metrics`, which allocates the row and
        // owns both its WidgetInfo and its focus ring.
        egui::Sense::click(),
    );
    // One level deeper than the row draws itself: the rail's own level 0 is
    // the section band above it, which is what Left climbs out to.
    rail::row(ui, &response, level + 1, None);
    response
}

/// [`schematic_nav_row_indented_response`] at `level` whose `meta` `fit`
/// fits to the room the row leaves it, where cutting it at its end would cut
/// a value in two.
pub fn schematic_nav_row_fitted_response(
    ui: &mut Ui,
    icon: WorkbenchIcon,
    label: &str,
    meta: &str,
    fit: MetaFit<'_>,
    level: usize,
) -> Response {
    let response = nav_row_fitted(
        ui,
        icon,
        label,
        false,
        Some(meta),
        Some(fit),
        level,
        false,
        SCHEMATIC_NAV_ROW_HEIGHT,
        SCHEMATIC_NAV_LABEL_SIZE,
        SCHEMATIC_NAV_META_SIZE,
        false,
        false,
        // accessibility-pointer-shim: the sense is forwarded to
        // `nav_row_fitted`, which allocates the row and owns both its
        // WidgetInfo and its focus ring.
        egui::Sense::click(),
    );
    rail::row(ui, &response, level + 1, None);
    response
}

pub fn schematic_nav_row_indented_drag_response(
    ui: &mut Ui,
    icon: WorkbenchIcon,
    label: &str,
    selected: bool,
    meta: Option<&str>,
    level: usize,
    mono: bool,
    expanded: bool,
    child_guide: bool,
) -> Response {
    // accessibility-pointer-shim: same forwarding wrapper, drag variant.
    // A finger drawn along a list scrolls it, so on touch the row senses
    // no drag of its own and its caller carries it sideways.
    let mut sense = egui::Sense::click();
    if !Tokens::get(ui.ctx()).touch {
        sense |= egui::Sense::DRAG;
    }
    let response = nav_row_indented_styled_with_metrics(
        ui,
        icon,
        label,
        selected,
        meta,
        level,
        mono,
        SCHEMATIC_NAV_ROW_HEIGHT,
        SCHEMATIC_NAV_LABEL_SIZE,
        SCHEMATIC_NAV_META_SIZE,
        expanded,
        child_guide,
        sense,
    );
    rail::row(ui, &response, level + 1, None);
    response
}
