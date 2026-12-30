//! Application title bar and complete implemented menu taxonomy.

use egui::{
    Align, Align2, Context, Frame, Id, Key, Layout, Modifiers, Panel, PointerButton, Popup, Rect,
    Response, Sense, Ui, Vec2,
};

use crate::ui::theme::{self, FontWeight};
use crate::ui::tokens::{self, Tokens};
use crate::workbench::framework::host::{Host, Point};
use crate::workbench::framework::workbench_host::WorkbenchHost;

use super::super::layout::LayoutSpec;
use crate::ui::panels::WorkbenchIcon;
use crate::workbench::framework::command_registry::CommandAvailability;
use crate::workbench::framework::command_registry::ids;
use rspice_app_services::workbench::slots::platform::open_project_title;

pub mod application_menus;
mod keyboard;
pub mod menu_entries;
mod menu_row;
use application_menus::{
    ALL_MENUS, ApplicationMenu, configure_menu_popup, file_menu_shows_exit, menu_popup_max_height,
};
pub use application_menus::{
    context_menu_below, context_menu_over, context_menu_under_row, source_editor_context_menu_over,
};
use keyboard::{
    InitialMenuFocus, MENU_RENDER_STATE_ID, MenuRenderState, MenuRowRecord, RowActivation,
    SUBMENU_OPEN_REQUEST, access_cues_shown, access_keys_apply_here, begin_menu_render,
    claim_menu_keys, finish_menu_render, handle_menu_bar_keyboard, handle_popup_keyboard,
    hold_access_letters, record_menu_row, step_menu_row_focus, take_row_access,
    typeahead_menu_row_focus,
};
use menu_entries::{MenuChoice, MenuEntry, menu_rows, show_scrolled_menu_rows};
use menu_row::{MenuRowLead, MenuRowTrailing, paint_access_label, paint_menu_row};

/// The narrowest a menu popup is; it widens to fit its longest row up to
/// [`MENU_MAX_OUTER_WIDTH`].
pub const MENU_OUTER_WIDTH: f32 = 244.0;
const MENU_MAX_OUTER_WIDTH: f32 = 360.0;
pub const MENU_MARGIN: f32 = 5.0;
pub const MENU_BORDER_WIDTH: f32 = 1.0;
pub const MENU_CONTENT_WIDTH: f32 = MENU_OUTER_WIDTH - 2.0 * (MENU_MARGIN + MENU_BORDER_WIDTH);
pub const MENU_MAX_CONTENT_WIDTH: f32 =
    MENU_MAX_OUTER_WIDTH - 2.0 * (MENU_MARGIN + MENU_BORDER_WIDTH);
pub use crate::ui::tokens::MENU_ROW_HEIGHT;
pub const MENU_POPUP_GAP: f32 = 2.0;
const SEARCH_KEYCAP_HEIGHT: f32 = 18.0;
pub const SEARCH_KEYCAP_MIN_WIDTH: f32 = 19.0;
pub const SEARCH_KEYCAP_INLINE_PADDING: f32 = 4.0;
pub const SEARCH_KEYCAP_BORDER_WIDTH: f32 = 1.0;
const BRAND_WORDMARK_WIDTH: f32 = 88.0;

pub fn show(
    root: &mut Ui,
    app: &mut impl WorkbenchHost<Menu = ApplicationMenu, MenuEntry = MenuEntry>,
    layout: LayoutSpec,
) {
    let ctx = root.ctx().clone();
    let ctx = &ctx;
    let t = Tokens::get(ctx);
    let viewport_width = ctx.content_rect().width();
    let menu_projection = MenuProjection::for_layout(viewport_width, layout.compact_shell);
    let large_targets = viewport_width <= 820.0;
    Panel::top("workbench.title_bar")
        .exact_size(layout.title_bar_height)
        .frame(Frame::new().fill(t.color.bg_panel))
        .show_separator_line(false)
        .show(root, |ui| {
            let rect = ui.max_rect();
            let account_initials = account_initials(app);
            // Keep both one-pixel rules fully inside the panel clip. A stroke
            // centered exactly on `rect.top()` loses half its coverage in the
            // browser renderer and can disappear at common display scales.
            let (separator_top, separator_bottom) = title_bar_separator_positions(rect);
            ui.painter().hline(
                rect.x_range(),
                separator_top,
                egui::Stroke::new(1.0, t.color.border_strong),
            );
            ui.painter().hline(
                rect.x_range(),
                separator_bottom,
                egui::Stroke::new(1.0, t.color.border),
            );
            ui.ctx().accesskit_node_builder(ui.id(), |node| {
                node.set_role(egui::accesskit::Role::Banner);
                node.set_label("Application title bar");
            });
            ui.horizontal_centered(|ui| {
                ui.spacing_mut().item_spacing.x = 0.0;
                if viewport_width <= 820.0 {
                    ui.add_space(5.0);
                }
                let application_menu = brand(
                    ui,
                    app,
                    menu_projection.shows_title_context(),
                    layout.title_bar_height,
                    large_targets,
                    layout.compact_shell && viewport_width > 820.0,
                );
                menus_after(
                    ui,
                    app,
                    MenuBarPresentation {
                        projection: menu_projection,
                        title_bar_height: layout.title_bar_height,
                    },
                    application_menu,
                );
                let context_left = ui.available_rect_before_wrap().left();
                let mut context_right = ui.max_rect().right();

                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    ui.spacing_mut().item_spacing.x = 4.0;
                    ui.add_space(if viewport_width <= 820.0 { 5.0 } else { 7.0 });
                    if viewport_width > 560.0 {
                        // A build with no cloud has no account to open.
                        if app.availability(ids::ACCOUNT_ORGANIZATION)
                            != CommandAvailability::Hidden
                            && account_action(ui, account_initials.as_deref(), large_targets)
                        {
                            app.execute(ids::ACCOUNT_ORGANIZATION);
                        }
                        if icon_action(
                            ui,
                            WorkbenchIcon::Settings,
                            "Open preferences",
                            large_targets,
                        ) {
                            app.execute(ids::PREFERENCES);
                        }
                    }
                    if search_button(ui, app, viewport_width, large_targets) {
                        app.execute(ids::COMMAND_PALETTE);
                    }
                    app.contribute(Point::Presence { large_targets }, ui);
                    context_right = ui.available_rect_before_wrap().right();
                });
                let opens_note = paint_title_context(
                    ui,
                    app,
                    egui::Rect::from_x_y_ranges(
                        context_left..=context_right,
                        ui.max_rect().y_range(),
                    ),
                    !menu_projection.shows_title_context(),
                    title_context_is_left_aligned(viewport_width, layout.compact_shell),
                );
                if opens_note {
                    app.open_title_note();
                }
            });
        });
}

pub fn title_bar_separator_positions(rect: egui::Rect) -> (f32, f32) {
    (
        (rect.top() + 0.5).min(rect.bottom()),
        (rect.bottom() - 0.5).max(rect.top()),
    )
}

pub fn title_context_is_left_aligned(viewport_width: f32, compact_shell: bool) -> bool {
    compact_shell && viewport_width > 820.0
}

/// How the bar offers the application menus.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MenuProjection {
    /// One Menu button holding every menu as a submenu, with touch rows:
    /// phone widths and the compact shell.
    Compact,
    /// Every menu on the bar. It never hides one: where space is short,
    /// the centred title shortens instead.
    All,
}

impl MenuProjection {
    pub const fn for_layout(viewport_width: f32, compact_shell: bool) -> Self {
        if compact_shell || viewport_width <= 820.0 {
            Self::Compact
        } else {
            Self::All
        }
    }

    pub const fn visible_menus(self) -> &'static [ApplicationMenu] {
        match self {
            Self::Compact => &[],
            Self::All => &ALL_MENUS,
        }
    }

    pub const fn shows_title_context(self) -> bool {
        matches!(self, Self::All)
    }
}

/// The brand at the bar's left: on the macOS desktop the RSpice menu's
/// trigger, returned so the bar's keys reach it; elsewhere the way to the
/// project overview.
fn brand(
    ui: &mut Ui,
    app: &mut impl WorkbenchHost<Menu = ApplicationMenu, MenuEntry = MenuEntry>,
    show_wordmark: bool,
    height: f32,
    large_target: bool,
    retain_desktop_width: bool,
) -> Option<MenuTriggerResponse> {
    let t = Tokens::get(ui.ctx());
    let width = if show_wordmark || retain_desktop_width {
        // Icon (20), 7 px lockup gap, measured wordmark, and 10 px end
        // padding. The previous 112 px minimum came from the HTML mock's
        // generic lockup rule and left a conspicuous empty block before File.
        BRAND_WORDMARK_WIDTH
    } else if large_target {
        44.0
    } else {
        34.0
    };
    if application_menus::shows_application_menu(
        crate::workbench::app_state::session::shortcuts::runtime_command_platform(ui.ctx()),
        ui.ctx().os(),
    ) {
        let entries = app.application_menu();
        return Some(menu_trigger(
            ui,
            app,
            MenuTriggerKey::RSpice,
            MenuTriggerPresentation {
                width,
                height,
                face: TriggerFace::Brand {
                    wordmark: show_wordmark,
                    wide: show_wordmark || retain_desktop_width,
                },
            },
            entries,
        ));
    }
    let (rect, response) = ui.allocate_exact_size(Vec2::new(width, height), Sense::click());
    response.widget_info(|| {
        egui::WidgetInfo::labeled(
            egui::WidgetType::Button,
            ui.is_enabled(),
            "RSpice project overview",
        )
    });
    if response.hovered() {
        ui.painter().rect_filled(rect, 0.0, t.color.bg_hover);
    }
    paint_brand(
        ui,
        rect,
        show_wordmark,
        show_wordmark || retain_desktop_width,
    );
    if response.clicked() {
        app.execute(ids::PROJECT_WORKSPACE);
    }
    theme::paint_focus_ring_outset(ui, &response, rect);
    response.on_hover_text("RSpice project overview");
    None
}

/// The brand's mark in `rect`, and its wordmark after it when `wordmark`;
/// `wide` is the width that holds the wordmark, kept with or without it.
fn paint_brand(ui: &Ui, rect: Rect, wordmark: bool, wide: bool) {
    let t = Tokens::get(ui.ctx());
    let icon_center_x = if wide {
        rect.left() + 21.0
    } else {
        rect.left() + 17.0
    };
    WorkbenchIcon::Brand.paint(
        ui.painter(),
        egui::Rect::from_center_size(
            egui::Pos2::new(icon_center_x, rect.center().y),
            Vec2::splat(20.0),
        ),
        t.color.accent,
    );
    if wordmark {
        ui.painter().text(
            egui::Pos2::new(rect.left() + 38.0, rect.center().y),
            egui::Align2::LEFT_CENTER,
            "RSpice",
            theme::sans(tokens::FS_2, FontWeight::SemiBold),
            t.color.text,
        );
    }
}

pub fn menus(
    ui: &mut Ui,
    app: &mut impl WorkbenchHost<Menu = ApplicationMenu, MenuEntry = MenuEntry>,
    projection: MenuProjection,
    title_bar_height: f32,
) {
    menus_after(
        ui,
        app,
        MenuBarPresentation {
            projection,
            title_bar_height,
        },
        None,
    );
}

/// How the bar's menus are laid out.
#[derive(Debug, Clone, Copy)]
struct MenuBarPresentation {
    projection: MenuProjection,
    title_bar_height: f32,
}

/// The menus, after the trigger the brand drew when it opens the RSpice
/// menu, which the bar's keys then reach first.
fn menus_after(
    ui: &mut Ui,
    app: &mut impl WorkbenchHost<Menu = ApplicationMenu, MenuEntry = MenuEntry>,
    presentation: MenuBarPresentation,
    leading: Option<MenuTriggerResponse>,
) {
    let MenuBarPresentation {
        projection,
        title_bar_height,
    } = presentation;
    let bar_width = menu_bar_width(ui, projection);
    let mut triggers: Vec<MenuTriggerResponse> = leading.into_iter().collect();
    let menu_bar = ui.allocate_ui_with_layout(
        Vec2::new(bar_width, title_bar_height),
        Layout::left_to_right(Align::Center),
        |ui| {
            // These triggers own their painting and their popup contract. A
            // second `egui::MenuBar` wrapper adds an implicit horizontal row
            // around the already exact-height title track; under some scale
            // factors that row can round beyond the 35 px panel and clip the
            // menu labels to a narrow strip. Keep one exact geometry owner,
            // matching the mockup's fixed-height `.menu-bar` flex track.
            ui.spacing_mut().item_spacing.x = 0.0;
            for &menu in projection.visible_menus() {
                triggers.push(top_menu(ui, app, menu, title_bar_height));
            }
            if projection == MenuProjection::Compact {
                triggers.push(compact_menu_button(ui, app, title_bar_height));
            }
        },
    );
    ui.ctx()
        .accesskit_node_builder(menu_bar.response.id, |node| {
            node.set_role(egui::accesskit::Role::Menu);
            node.set_label("Application menu");
        });
    handle_menu_bar_keyboard(ui.ctx(), &triggers, !app.application_modal_open());
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum MenuTriggerKey {
    Application(ApplicationMenu),
    /// The compact layout's one button, holding every menu.
    Compact,
    /// The brand on the macOS desktop, opening the RSpice menu.
    RSpice,
}

impl MenuTriggerKey {
    fn label(self) -> &'static str {
        match self {
            Self::Application(menu) => menu.label(),
            Self::Compact => COMPACT_MENU_LABEL,
            Self::RSpice => "RSpice",
        }
    }

    /// The letter that opens the menu with Alt on Windows and Linux.
    pub const fn access(self) -> Option<char> {
        match self {
            Self::Application(menu) => Some(menu.access_key()),
            Self::Compact => Some('M'),
            Self::RSpice => None,
        }
    }
}

const COMPACT_MENU_LABEL: &str = "Menu";

#[derive(Clone)]
struct MenuTriggerResponse {
    key: MenuTriggerKey,
    popup_id: Id,
    response: Response,
}

#[derive(Debug, Clone, Copy)]
struct MenuTriggerPresentation {
    width: f32,
    height: f32,
    face: TriggerFace,
}

/// What a trigger shows.
#[derive(Debug, Clone, Copy)]
enum TriggerFace {
    /// Its menu's name.
    Label,
    /// The brand's mark, and its wordmark when `wordmark`, in the width that
    /// holds the wordmark when `wide`.
    Brand { wordmark: bool, wide: bool },
}

fn menu_bar_width(ui: &Ui, projection: MenuProjection) -> f32 {
    match projection {
        MenuProjection::All => projection
            .visible_menus()
            .iter()
            .map(|menu| menu_trigger_width(ui, menu.label()))
            .sum::<f32>(),
        MenuProjection::Compact => menu_trigger_width(ui, COMPACT_MENU_LABEL),
    }
}

/// A bar trigger's width: its label and 7 pt either side.
fn menu_trigger_width(ui: &Ui, label: &str) -> f32 {
    let font = theme::sans(tokens::FS_1, FontWeight::Regular);
    ui.painter()
        .layout_no_wrap(label.to_owned(), font, egui::Color32::WHITE)
        .size()
        .x
        + 14.0
}

fn top_menu(
    ui: &mut Ui,
    app: &mut impl WorkbenchHost<Menu = ApplicationMenu, MenuEntry = MenuEntry>,
    menu: ApplicationMenu,
    title_bar_height: f32,
) -> MenuTriggerResponse {
    let width = menu_trigger_width(ui, menu.label());
    let entries = app.menu_entries(menu);
    menu_trigger(
        ui,
        app,
        MenuTriggerKey::Application(menu),
        MenuTriggerPresentation {
            width,
            height: title_bar_height,
            face: TriggerFace::Label,
        },
        entries,
    )
}

/// The compact layout's Menu button: every application menu as a submenu.
fn compact_menu_button(
    ui: &mut Ui,
    app: &mut impl WorkbenchHost<Menu = ApplicationMenu, MenuEntry = MenuEntry>,
    title_bar_height: f32,
) -> MenuTriggerResponse {
    let width = menu_trigger_width(ui, COMPACT_MENU_LABEL).max(tokens::TOUCH_TARGET);
    let entries = app.compact_menu();
    menu_trigger(
        ui,
        app,
        MenuTriggerKey::Compact,
        MenuTriggerPresentation {
            width,
            height: title_bar_height,
            face: TriggerFace::Label,
        },
        entries,
    )
}

fn menu_trigger(
    ui: &mut Ui,
    app: &mut impl WorkbenchHost,
    key: MenuTriggerKey,
    presentation: MenuTriggerPresentation,
    entries: &[MenuEntry],
) -> MenuTriggerResponse {
    let MenuTriggerPresentation {
        width,
        height,
        face,
    } = presentation;
    let t = Tokens::get(ui.ctx());
    let id = Id::new(("workbench.title_menu.trigger", key));
    let (_, rect) = ui.allocate_space(Vec2::new(width, height));
    let response = ui
        .interact(rect, id, Sense::click())
        .on_hover_text(key.label());
    response.widget_info(|| {
        egui::WidgetInfo::labeled(egui::WidgetType::Button, ui.is_enabled(), key.label())
    });
    let popup_id = Popup::default_response_id(&response);
    let was_open = Popup::is_id_open(ui.ctx(), popup_id);
    let another_application_menu_is_open = known_application_popup_ids()
        .into_iter()
        .any(|candidate| candidate != popup_id && Popup::is_id_open(ui.ctx(), candidate));
    let keyboard_focus = if response.has_focus() {
        if ui
            .ctx()
            .input_mut(|input| input.consume_key(Modifiers::NONE, Key::ArrowDown))
        {
            Some(InitialMenuFocus::First)
        } else if ui
            .ctx()
            .input_mut(|input| input.consume_key(Modifiers::NONE, Key::ArrowUp))
        {
            Some(InitialMenuFocus::Last)
        } else if ui.ctx().input_mut(|input| {
            input.consume_key(Modifiers::NONE, Key::Enter)
                || input.consume_key(Modifiers::NONE, Key::Space)
        }) || (response.clicked() && !response.clicked_by(PointerButton::Primary))
        {
            Some(InitialMenuFocus::First)
        } else {
            None
        }
    } else {
        None
    };
    if let Some(initial_focus) = keyboard_focus {
        ui.ctx().data_mut(|data| {
            data.insert_temp(popup_id.with("initial_focus"), initial_focus);
        });
    }

    let open_for_paint = was_open
        || response.clicked()
        || keyboard_focus.is_some()
        || (response.hovered() && another_application_menu_is_open);
    if response.hovered() || response.has_focus() || open_for_paint {
        ui.painter().rect_filled(
            rect,
            0.0,
            if open_for_paint {
                t.color.bg_active
            } else {
                t.color.bg_hover
            },
        );
    }
    let ink = if response.hovered() || response.has_focus() || open_for_paint {
        t.color.text
    } else {
        t.color.text_dim
    };
    match face {
        TriggerFace::Label => paint_access_label(
            ui.painter(),
            rect.center(),
            egui::Align2::CENTER_CENTER,
            key.label().to_owned(),
            theme::sans(tokens::FS_1, FontWeight::Regular),
            ink,
            key.access().filter(|_| access_cues_shown(ui.ctx())),
        ),
        TriggerFace::Brand { wordmark, wide } => paint_brand(ui, rect, wordmark, wide),
    }
    theme::paint_focus_ring_outset(ui, &response, rect);

    // A press on a greyed row leaves the menu open, as a native menu does,
    // so a tap there can say why it is grey; a row that is chosen closes the
    // menu itself.
    let popup = crate::ui::widgets::menu_popup(&response)
        .gap(MENU_POPUP_GAP)
        .close_behavior(egui::PopupCloseBehavior::CloseOnClickOutside)
        .show(|ui| {
            let rows = menu_rows(entries, app, ui.ctx());
            configure_menu_popup(ui, &rows);
            ui.ctx().accesskit_node_builder(popup_id, |node| {
                node.set_role(egui::accesskit::Role::Menu);
                node.set_label(format!("{} menu", key.label()));
            });
            begin_menu_render(ui.ctx(), popup_id);
            let choice = show_scrolled_menu_rows(ui, key, &rows);
            let render_state = finish_menu_render(ui.ctx());
            let typed = handle_popup_keyboard(ui.ctx(), popup_id, &response, &render_state.rows);
            if typed.is_some() {
                ui.close();
            }
            choice.or(typed)
        });
    let popup_shown = popup.is_some();
    if let Some(choice) = popup.and_then(|shown| shown.inner) {
        // The keyboard goes back to what had it before the menu, a text or
        // a field, or to the canvas for its single keys, and not to the
        // menu's title. The command runs after, so one that puts the
        // keyboard somewhere, as Find does, has the last word.
        response.surrender_focus();
        keyboard::return_keyboard_after_click(ui.ctx());
        crate::workbench::app_state::session::shortcuts::return_engineering_canvas_focus(ui.ctx());
        choice.run(app);
    } else if was_open && keyboard_focus.is_none() && response.clicked() {
        // A press on the title of the open menu closes it.
        keyboard::return_keyboard_after_click(ui.ctx());
    }
    if keyboard_focus.is_some() || (response.hovered() && another_application_menu_is_open) {
        // Opening after `Popup::show` keeps egui's toggle policy from closing a
        // custom keyboard/hover request during the same pass. Memory owns the
        // popup from the next pass onward, exactly like adjacent-menu
        // navigation handled after all triggers render.
        Popup::open_id(ui.ctx(), popup_id);
    }
    let is_open = popup_shown || Popup::is_id_open(ui.ctx(), popup_id);
    let access_key = key
        .access()
        .filter(|_| access_keys_apply_here(ui.ctx()))
        .map(|letter| format!("Alt+{letter}"));
    ui.ctx().accesskit_node_builder(response.id, |node| {
        node.set_role(egui::accesskit::Role::MenuItem);
        node.set_label(key.label());
        node.set_expanded(is_open);
        // A keyboard request can mark the popup open a frame before it
        // exists. Windows UI Automation resolves every target immediately.
        if popup_shown {
            node.set_controls([popup_id.accesskit_id()]);
        } else {
            node.clear_controls();
        }
        if let Some(access_key) = access_key {
            node.set_access_key(access_key);
        }
    });

    MenuTriggerResponse {
        key,
        popup_id,
        response,
    }
}

fn known_application_popup_ids() -> Vec<Id> {
    ALL_MENUS
        .into_iter()
        .map(|menu| {
            Id::new((
                "workbench.title_menu.trigger",
                MenuTriggerKey::Application(menu),
            ))
            .with("popup")
        })
        .chain(
            [MenuTriggerKey::Compact, MenuTriggerKey::RSpice]
                .map(|key| Id::new(("workbench.title_menu.trigger", key)).with("popup")),
        )
        .collect()
}

/// Paint the project's name, and beside it what is said of its last Save.
/// Returns whether that was pressed.
pub fn paint_title_context(
    ui: &mut Ui,
    app: &impl WorkbenchHost,
    bounds: egui::Rect,
    compact: bool,
    left_aligned: bool,
) -> bool {
    if bounds.width() < 40.0 {
        return false;
    }
    let t = Tokens::get(ui.ctx());
    let dirty = app.title_has_unsaved_work();
    let cell = active_title_cell(app);
    let full = title_context_text(app, compact);
    let font = theme::sans(tokens::FS_1, FontWeight::Regular);
    let clip = bounds.shrink2(egui::vec2(5.0, 0.0));
    let painter = ui.painter().with_clip_rect(clip);
    let text_origin = if left_aligned {
        bounds.left() + 12.0
    } else {
        bounds.left() + 5.0
    };
    let available_text_width = (clip.right() - text_origin).max(12.0);
    // Unsaved project changes are a `*` after the title, as Virtuoso and ADS
    // mark them. The marker is set aside before the name is shortened, so a
    // narrow title loses letters of the name, never the marker.
    let marker_width = if dirty {
        painter
            .layout_no_wrap(UNSAVED_TITLE_MARKER.to_owned(), font.clone(), t.color.text)
            .size()
            .x
    } else {
        0.0
    };
    let note = app.title_note();
    let words = note.as_ref().map(|note| {
        let color = if note.warns {
            t.color.warn
        } else {
            t.color.text_dim
        };
        painter.layout_no_wrap(note.words.clone(), font.clone(), color)
    });
    let beside = |words: &std::sync::Arc<egui::Galley>| TITLE_NOTE_GAP + words.size().x;
    // A warning takes its room from the name. Other words go before the name
    // is shortened.
    let warning_width = (words.as_ref())
        .filter(|_| note.as_ref().is_some_and(|note| note.warns))
        .map(beside)
        .filter(|width| available_text_width - width >= LEAST_NAME_WIDTH);
    let name_room = available_text_width - warning_width.unwrap_or(0.0);
    let mut text = ellipsize_to_width(&painter, &full, &font, (name_room - marker_width).max(12.0));
    if dirty {
        text.push_str(UNSAVED_TITLE_MARKER);
    }
    let galley = painter.layout_no_wrap(text, font, t.color.text);
    let name_width = galley.size().x;
    let words = words.filter(|words| {
        warning_width.is_some() || name_width + beside(words) <= available_text_width
    });
    let total_width = name_width
        + words
            .as_ref()
            .map_or(0.0, |words| TITLE_NOTE_GAP + words.size().x);
    let left = if left_aligned {
        text_origin
    } else {
        (bounds.center().x - total_width * 0.5).max(bounds.left() + 5.0)
    };
    painter.galley(
        egui::pos2(left, bounds.center().y - galley.size().y * 0.5),
        galley,
        t.color.text,
    );

    let status = ui.interact(
        bounds,
        Id::new("workbench.title_context.status"),
        Sense::hover(),
    );
    if status.hovered() {
        let project = &app.model().workspace.content.project;
        let file = project.path.as_deref();
        let file = file.filter(|_| app.platform().project_lifecycle.is_open());
        let hover = file
            .map(crate::diagnostics::display_source_path)
            .into_iter()
            .chain(
                dirty
                    .then(|| "You have unsaved changes. Save the project to keep them.".to_owned()),
            )
            // Words the bar has no room for are still read by pointing at the name.
            .chain(
                note.as_ref()
                    .filter(|_| words.is_none())
                    .map(|note| note.words.clone()),
            )
            .collect::<Vec<_>>();
        if !hover.is_empty() {
            status.clone().on_hover_text(hover.join("\n"));
        }
    }
    if let Some(changes_in) = note.as_ref().and_then(|note| note.changes_in) {
        ui.ctx().request_repaint_after(changes_in);
    }
    let pressed = words.is_some_and(|words| {
        let at = egui::pos2(
            left + name_width + TITLE_NOTE_GAP,
            bounds.center().y - words.size().y * 0.5,
        );
        title_note_button(ui, &painter, at, words, bounds)
    });
    ui.ctx().accesskit_node_builder(status.id, |node| {
        node.set_role(egui::accesskit::Role::Status);
        if app.platform().project_lifecycle.is_open() {
            let said = note.map_or_else(String::new, |note| format!("; {}", note.words));
            node.set_label(format!(
                "Active project: {}; {}; {}{said}",
                open_project_title(app.model(), app.platform()),
                cell,
                if dirty {
                    "unsaved changes"
                } else {
                    "all changes saved"
                }
            ));
        } else {
            node.set_label(if dirty {
                "Drawing has unsaved changes"
            } else {
                "No project open"
            });
        }
    });
    pressed
}

/// The words beside the project's name, which open what they tell of.
fn title_note_button(
    ui: &Ui,
    painter: &egui::Painter,
    at: egui::Pos2,
    words: std::sync::Arc<egui::Galley>,
    bounds: egui::Rect,
) -> bool {
    let place = egui::Rect::from_min_size(at, words.size());
    let hit = egui::Rect::from_x_y_ranges(place.x_range(), bounds.y_range());
    let response = ui
        .interact(
            hit.expand2(egui::vec2(4.0, 0.0)),
            Id::new("workbench.title_context.note"),
            Sense::click(),
        )
        .on_hover_cursor(egui::CursorIcon::PointingHand);
    let said = words.job.text.clone();
    response.widget_info(|| egui::WidgetInfo::labeled(egui::WidgetType::Button, true, &said));
    let color = Tokens::get(ui.ctx()).color.text;
    if response.hovered() {
        painter.galley_with_override_text_color(at, words, color);
    } else {
        painter.galley(at, words, color);
    }
    theme::paint_focus_ring_outset(ui, &response, place.expand2(egui::vec2(4.0, 2.0)));
    response.clicked()
}

/// What follows the title while the project has unsaved changes.
const UNSAVED_TITLE_MARKER: &str = "*";
/// The air between the project's name and the words beside it.
const TITLE_NOTE_GAP: f32 = 12.0;
/// The least of the project's name that stays beside a warning.
const LEAST_NAME_WIDTH: f32 = 80.0;

/// The text the centred title paints.
///
/// This carried `#[cfg(test)]` while the painter above inlined only its
/// project-name branch, so the closed-project rule was asserted by a test
/// against a function the application never called and the shipped title read
/// "Untitled Project" with nothing open.
pub fn title_context_text(app: &impl WorkbenchHost, compact: bool) -> String {
    if !app.platform().project_lifecycle.is_open() {
        if let Some(file) = app
            .model()
            .schematic
            .session
            .current_file
            .as_deref()
            .and_then(std::path::Path::file_name)
        {
            return file.to_string_lossy().into_owned();
        }
        return if compact {
            "No project open"
        } else {
            "RSpice Workbench"
        }
        .to_owned();
    }
    if compact {
        active_title_cell(app)
    } else {
        // On desktop the active cell/view already appears in both the
        // document tab and the local canvas breadcrumb. Keep the centered
        // title scoped to project identity so the shell does not repeat the
        // same context three times.
        open_project_title(app.model(), app.platform())
    }
}

pub fn ellipsize_to_width(
    painter: &egui::Painter,
    value: &str,
    font: &egui::FontId,
    maximum_width: f32,
) -> String {
    if painter
        .layout_no_wrap(value.to_owned(), font.clone(), egui::Color32::WHITE)
        .size()
        .x
        <= maximum_width
    {
        return value.to_owned();
    }
    let characters = value.chars().collect::<Vec<_>>();
    let mut low = 0_usize;
    let mut high = characters.len();
    while low < high {
        let mid = (low + high).div_ceil(2);
        let candidate = characters[..mid]
            .iter()
            .copied()
            .chain(std::iter::once('…'))
            .collect::<String>();
        let fits = painter
            .layout_no_wrap(candidate, font.clone(), egui::Color32::WHITE)
            .size()
            .x
            <= maximum_width;
        if fits {
            low = mid;
        } else {
            high = mid - 1;
        }
    }
    characters[..low]
        .iter()
        .copied()
        .chain(std::iter::once('…'))
        .collect()
}

pub fn active_title_cell(app: &impl WorkbenchHost) -> String {
    if !app.platform().project_lifecycle.is_open() {
        return "No project open".to_owned();
    }
    app.title_cell(app.workbench().workspace)
}

fn ellipsize(value: &str, maximum_characters: usize) -> String {
    let count = value.chars().count();
    if count <= maximum_characters {
        return value.to_owned();
    }
    if maximum_characters <= 1 {
        return "…".to_owned();
    }
    let mut shortened = value
        .chars()
        .take(maximum_characters - 1)
        .collect::<String>();
    shortened.push('…');
    shortened
}

fn search_button(
    ui: &mut Ui,
    app: &impl WorkbenchHost,
    viewport_width: f32,
    large_target: bool,
) -> bool {
    let t = Tokens::get(ui.ctx());
    let shortcut = app.shortcut_label(
        ids::COMMAND_PALETTE,
        crate::workbench::app_state::session::shortcuts::runtime_command_platform(ui.ctx()),
        ui.ctx().os(),
    );
    let keycap = shortcut.replace('+', " ");
    let width = search_button_width(viewport_width, large_target);
    let height = if large_target { 44.0 } else { 25.0 };
    let icon_only = width <= 60.0;
    let (rect, response) = ui.allocate_exact_size(Vec2::new(width, height), Sense::click());
    response.widget_info(|| {
        egui::WidgetInfo::labeled(
            egui::WidgetType::Button,
            ui.is_enabled(),
            "Search and run a command",
        )
    });
    if !shortcut.is_empty() {
        ui.ctx().accesskit_node_builder(response.id, |node| {
            node.set_keyboard_shortcut(shortcut.as_str());
        });
    }
    if !icon_only {
        ui.painter().rect_filled(rect, t.radius, t.color.bg_inset);
    }
    ui.painter().rect_stroke(
        rect,
        t.radius,
        egui::Stroke::new(
            1.0,
            if response.hovered() || response.has_focus() {
                t.color.border_strong
            } else {
                t.color.border
            },
        ),
        egui::StrokeKind::Inside,
    );
    WorkbenchIcon::Search.paint(
        ui.painter(),
        egui::Rect::from_center_size(
            egui::Pos2::new(
                if icon_only {
                    rect.center().x
                } else {
                    rect.left() + 15.0
                },
                rect.center().y,
            ),
            Vec2::splat(16.0),
        ),
        if response.hovered() || response.has_focus() {
            t.color.text
        } else {
            t.color.text_dim
        },
    );
    if !icon_only {
        // CSS `kbd` uses border-box sizing with 4 px inline padding and a
        // 1 px border. Measure the invariant shortcut instead of forcing it
        // into a 36 px box; that fixed width clips the final glyph at the
        // workstation font metrics used by the mockup.
        let shortcut_width = search_keycap_width(ui, &keycap);
        let shortcut_rect = egui::Rect::from_center_size(
            egui::Pos2::new(rect.right() - 7.0 - shortcut_width * 0.5, rect.center().y),
            Vec2::new(shortcut_width, SEARCH_KEYCAP_HEIGHT),
        );
        let label_width = (shortcut_rect.left() - 7.0 - (rect.left() + 30.0)).max(8.0);
        let label = ellipsize(
            "Search commands",
            (label_width / 5.9).floor().max(1.0) as usize,
        );
        ui.painter().text(
            egui::Pos2::new(rect.left() + 30.0, rect.center().y),
            egui::Align2::LEFT_CENTER,
            label,
            theme::sans(tokens::FS_1, FontWeight::Regular),
            if response.hovered() || response.has_focus() {
                t.color.text
            } else {
                t.color.text_dim
            },
        );
        ui.painter()
            .rect_filled(shortcut_rect, 3.0, t.color.bg_panel_2);
        ui.painter().rect_stroke(
            shortcut_rect,
            3.0,
            egui::Stroke::new(1.0, t.color.border),
            egui::StrokeKind::Inside,
        );
        ui.painter().hline(
            shortcut_rect.x_range().shrink(3.0),
            shortcut_rect.bottom() - 1.0,
            egui::Stroke::new(1.0, t.color.border_strong),
        );
        ui.painter().text(
            shortcut_rect.center(),
            egui::Align2::CENTER_CENTER,
            &keycap,
            theme::mono(tokens::FS_1, FontWeight::Regular),
            t.color.text_faint,
        );
    }
    theme::paint_focus_ring_outset(ui, &response, rect);
    let tooltip = if shortcut.is_empty() {
        "Search and run a command".to_owned()
    } else {
        format!("Search and run a command ({shortcut})")
    };
    response.on_hover_text(tooltip).clicked()
}

pub fn search_keycap_width(ui: &Ui, shortcut: &str) -> f32 {
    let text_width = ui
        .painter()
        .layout_no_wrap(
            shortcut.to_owned(),
            theme::mono(tokens::FS_1, FontWeight::Regular),
            egui::Color32::WHITE,
        )
        .size()
        .x;
    (text_width + SEARCH_KEYCAP_INLINE_PADDING * 2.0 + SEARCH_KEYCAP_BORDER_WIDTH * 2.0)
        .max(SEARCH_KEYCAP_MIN_WIDTH)
}

pub fn search_button_width(viewport_width: f32, large_target: bool) -> f32 {
    if large_target {
        44.0
    } else if viewport_width <= 1020.0 {
        31.0
    } else {
        (viewport_width * 0.18).min(230.0)
    }
}

fn icon_action(ui: &mut Ui, icon: WorkbenchIcon, label: &str, large_target: bool) -> bool {
    let t = Tokens::get(ui.ctx());
    let size = if large_target {
        Vec2::splat(44.0)
    } else {
        Vec2::new(28.0, 27.0)
    };
    let (rect, response) = ui.allocate_exact_size(size, Sense::click());
    response.widget_info(|| {
        egui::WidgetInfo::labeled(egui::WidgetType::Button, ui.is_enabled(), label)
    });
    let active = response.hovered() || response.has_focus();
    if response.hovered() {
        ui.painter().rect_filled(rect, t.radius, t.color.bg_hover);
    }
    icon.paint(
        ui.painter(),
        egui::Rect::from_center_size(
            rect.center(),
            Vec2::splat(if large_target { 32.0 } else { 16.0 }),
        ),
        if active {
            t.color.text
        } else {
            t.color.text_dim
        },
    );
    theme::paint_focus_ring_outset(ui, &response, rect);
    response.on_hover_text(label).clicked()
}

/// The initials the account button shows, or `None` when no one is signed
/// in: the button then shows a generic person, not letters that name no one.
pub fn account_initials(app: &impl WorkbenchHost) -> Option<String> {
    let name = app.account_holder()?;
    Some(crate::ui::people::initials(&name)).filter(|initials| !initials.is_empty())
}

pub fn account_action(ui: &mut Ui, initials: Option<&str>, large_target: bool) -> bool {
    let t = Tokens::get(ui.ctx());
    let target_size = if large_target {
        Vec2::splat(44.0)
    } else {
        Vec2::new(28.0, 27.0)
    };
    let (target_rect, response) = ui.allocate_exact_size(target_size, Sense::click());
    let label = "Open account";
    response.widget_info(|| {
        egui::WidgetInfo::labeled(egui::WidgetType::Button, ui.is_enabled(), label)
    });
    if response.hovered() {
        ui.painter()
            .rect_filled(target_rect, t.radius, t.color.bg_hover);
    }
    let avatar_rect = Rect::from_center_size(
        target_rect.center(),
        Vec2::splat(if large_target { 28.0 } else { 24.0 }),
    );
    ui.painter().circle_filled(
        avatar_rect.center(),
        avatar_rect.width() * 0.5,
        t.color.bg_panel_2,
    );
    ui.painter().circle_stroke(
        avatar_rect.center(),
        avatar_rect.width() * 0.5,
        egui::Stroke::new(1.0, t.color.border_strong),
    );
    let ink = if response.hovered() || response.has_focus() {
        t.color.text
    } else {
        t.color.text_dim
    };
    match initials {
        Some(initials) => {
            ui.painter().text(
                avatar_rect.center(),
                Align2::CENTER_CENTER,
                initials,
                theme::sans(tokens::FS_0, FontWeight::SemiBold),
                ink,
            );
        }
        None => paint_person(ui.painter(), avatar_rect, ink),
    }
    theme::paint_focus_ring_outset(ui, &response, target_rect);
    response.on_hover_text(label).clicked()
}

/// A person in the avatar's ring: a head over the curve of the shoulders,
/// which run on past the ring and are cut by it, so the two shapes never
/// close into a figure eight. The head and the shoulders' crown sit either
/// side of the ring's centre.
fn paint_person(painter: &egui::Painter, ring: Rect, ink: egui::Color32) {
    let center = ring.center();
    let radius = ring.width().min(ring.height()) * 0.5;
    let stroke = egui::Stroke::new(1.2, ink);
    painter.circle_stroke(
        center + Vec2::new(0.0, -0.3 * radius),
        0.28 * radius,
        stroke,
    );
    // The upper half of a circle below the ring's centre, kept where it is
    // inside the ring's stroke.
    let shoulders = center + Vec2::new(0.0, 0.9 * radius);
    let span = 0.66 * radius;
    let inside = radius - 1.0;
    let points = (0..=48)
        .map(|step| {
            let angle = std::f32::consts::PI * (1.0 + step as f32 / 48.0);
            shoulders + Vec2::new(angle.cos(), angle.sin()) * span
        })
        .filter(|point| point.distance(center) <= inside)
        .collect::<Vec<_>>();
    painter.add(egui::Shape::line(points, stroke));
}
