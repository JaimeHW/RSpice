//! Context toolbar.  Tool groups change with the canonical workspace while
//! global run state remains visible at the trailing edge.

pub mod overflow;

use egui::{Align, Context, Frame, Layout, Panel, Ui, Vec2};

use crate::state::command_catalog::CommandKey;
use crate::ui::theme::{self, FontWeight};
use crate::ui::tokens::{self, Tokens};
use crate::workbench::framework::command_registry::ids;
use crate::workbench::framework::feature::{
    Feature, ToolbarAction, ToolbarControlShow, ToolbarEntry, ToolbarIcon, ToolbarQuestion,
    ToolbarRun, ToolbarTool,
};
use crate::workbench::framework::host::{Point, ToolbarScope, ToolbarSlot};
use crate::workbench::framework::workbench_host::WorkbenchHost;

use super::super::layout::{LayoutSpec, RUN_CONFIG_CHIP_MAX_WIDTH};
use super::super::state::{Drawer, Workspace};
use crate::ui::panels::{
    WorkbenchIcon, icon_button, labeled_icon_button_named, labeled_icon_button_width,
};
use crate::workbench::framework::command_registry::CommandAvailability;

pub const TOOLBAR_CONTEXT_GAP: f32 = 3.0;

pub fn show<H: WorkbenchHost>(root: &mut Ui, app: &mut H, layout: LayoutSpec) {
    let ctx = root.ctx().clone();
    let ctx = &ctx;
    let t = Tokens::get(ctx);
    let viewport_width = ctx.content_rect().width();
    let padding = toolbar_horizontal_padding(viewport_width);
    let outer_gap = toolbar_outer_gap(viewport_width);
    let show_simulation_context = app.platform().project_lifecycle.is_open()
        && matches!(
            app.workbench().workspace,
            Workspace::Design | Workspace::Simulate | Workspace::Netlist
        );
    Panel::top("workbench.context_toolbar")
        .exact_size(layout.toolbar_height)
        .frame(Frame::new().fill(t.color.bg_panel))
        .show_separator_line(false)
        .show(root, |ui| {
            let rect = ui.max_rect();
            ui.painter().hline(
                rect.x_range(),
                (rect.bottom() - 0.5).max(rect.top()),
                egui::Stroke::new(1.0, t.color.border),
            );
            let toolbar = ui.horizontal_centered(|ui| {
                ui.spacing_mut().item_spacing.x = outer_gap;
                ui.add_space(padding);
                if layout.navigator_uses_drawer {
                    let navigator_toggle = icon_button(
                        ui,
                        WorkbenchIcon::Navigator,
                        "Open navigator",
                        app.workbench().drawer == Some(Drawer::Navigator),
                        panel_toggle_size(layout),
                    );
                    if navigator_toggle.clicked() {
                        let opening = app.workbench().drawer != Some(Drawer::Navigator);
                        remember_drawer_invoker(ui.ctx(), Drawer::Navigator, navigator_toggle.id);
                        if opening {
                            app.workbench_mut()
                                .outbox
                                .push(crate::workbench::framework::requests::FocusNavigatorSearch);
                            mark_drawer_focus_pending(ui.ctx(), Drawer::Navigator);
                        }
                        app.workbench_mut().toggle_drawer(Drawer::Navigator);
                    }
                }
                if app.platform().project_lifecycle.is_open() {
                    global_document_tools(ui, app, layout);
                }

                // Context tools own the flexible middle lane. The mockup
                // keeps navigator/run/inspector controls reachable and lets
                // this lane scroll when a dense engineering toolbar exceeds
                // the tablet or phone budget. The run controls keep the room
                // they drew in last frame, and the lane takes the rest.
                let context_width =
                    match drawn_trailing_width(ui, layout, outer_gap, show_simulation_context) {
                        Some(trailing) => (ui.available_width() - trailing - padding).max(1.0),
                        None => context_tools_width(
                            ui.available_width(),
                            layout,
                            padding,
                            outer_gap,
                            show_simulation_context,
                            reserved_run_control_width(ui, app, layout),
                        ),
                    };
                ui.data_mut(|data| {
                    data.insert_temp(context_lane_width_id(), context_width);
                });
                egui::ScrollArea::horizontal()
                    .id_salt("workbench.context_toolbar.tools")
                    .max_width(context_width)
                    .auto_shrink([false, true])
                    .scroll_bar_visibility(egui::scroll_area::ScrollBarVisibility::AlwaysHidden)
                    .show(ui, |ui| {
                        ui.spacing_mut().item_spacing.x = TOOLBAR_CONTEXT_GAP;
                        // The workspace's tools, and behind More tools
                        // whatever a narrow row has no slot for (U-11).
                        ui.horizontal_centered(|ui| {
                            overflow::reset::<H>(ui);
                            workspace_tools(ui, app, layout);
                            overflow::more_tools(ui, app, layout);
                        });
                    });

                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    ui.spacing_mut().item_spacing.x = TOOLBAR_CONTEXT_GAP;
                    ui.add_space(padding);
                    if layout.inspector_uses_drawer {
                        let inspector_toggle = icon_button(
                            ui,
                            WorkbenchIcon::Inspector,
                            "Open inspector",
                            app.workbench().drawer == Some(Drawer::Inspector),
                            panel_toggle_size(layout),
                        );
                        if inspector_toggle.clicked() {
                            let opening = app.workbench().drawer != Some(Drawer::Inspector);
                            remember_drawer_invoker(
                                ui.ctx(),
                                Drawer::Inspector,
                                inspector_toggle.id,
                            );
                            if opening {
                                mark_drawer_focus_pending(ui.ctx(), Drawer::Inspector);
                            }
                            app.workbench_mut().toggle_drawer(Drawer::Inspector);
                        }
                    }
                    if show_simulation_context {
                        let start = ui.cursor().max.x;
                        app.contribute(Point::Toolbar(ToolbarSlot::Trailing, layout), ui);
                        remember_run_controls_width(
                            ui,
                            layout,
                            start - ui.cursor().max.x - TOOLBAR_CONTEXT_GAP,
                        );
                    }
                });
            });
            ui.ctx()
                .accesskit_node_builder(toolbar.response.id, |node| {
                    node.set_role(egui::accesskit::Role::Toolbar);
                    node.set_label("Context toolbar");
                });
        });
}

/// Save is the only document command with identical meaning in every
/// workspace. Keep it outside the horizontally scrolling context-tool lane so
/// it remains reachable even when a dense engineering toolbar overflows.
fn global_document_tools(ui: &mut egui::Ui, app: &mut impl WorkbenchHost, layout: LayoutSpec) {
    let dirty = crate::workbench::lifecycle::project_lifecycle::has_unsaved_changes(app.session());
    let shortcut = app.shortcut_label(
        ids::SAVE,
        crate::workbench::app_state::session::shortcuts::runtime_command_platform(ui.ctx()),
        ui.ctx().os(),
    );
    let state_label = if dirty {
        "unsaved changes in this project"
    } else {
        "no unsaved changes"
    };
    let label = if shortcut.is_empty() {
        format!("Save \u{00b7} {state_label}")
    } else {
        format!("Save ({shortcut}) \u{00b7} {state_label}")
    };
    let availability = app.availability(ids::SAVE);
    let enabled = availability == CommandAvailability::Available;
    let response = ui
        .add_enabled_ui(enabled, |ui| {
            icon_button(
                ui,
                WorkbenchIcon::Save,
                &label,
                dirty,
                toolbar_icon_button_size(layout),
            )
        })
        .inner;
    let response = match availability {
        CommandAvailability::Disabled(reason) => response.on_disabled_hover_text(reason),
        CommandAvailability::Available | CommandAvailability::Hidden => response,
    };
    if enabled && !shortcut.is_empty() {
        ui.ctx().accesskit_node_builder(response.id, |node| {
            node.set_keyboard_shortcut(shortcut.as_str());
        });
    }
    if response.clicked() {
        app.execute(ids::SAVE);
    }
    // Outside the lane: its rule is drawn whatever the lane has room for.
    if layout.toolbar_tool_limit.is_none() {
        separator(ui);
    }
}

pub fn toolbar_horizontal_padding(viewport_width: f32) -> f32 {
    if viewport_width <= 560.0 {
        3.0
    } else if viewport_width <= 820.0 {
        5.0
    } else {
        8.0
    }
}

pub(in crate::workbench) fn drawer_owner(drawer: Drawer) -> &'static str {
    match drawer {
        Drawer::Navigator => "navigator",
        Drawer::Inspector => "inspector",
        Drawer::Workspaces => "workspaces",
    }
}

fn remember_drawer_invoker(ctx: &Context, drawer: Drawer, invoker: egui::Id) {
    ctx.data_mut(|data| {
        data.insert_temp(
            egui::Id::new(("workbench.drawer.invoker", drawer_owner(drawer))),
            invoker,
        );
    });
}

fn mark_drawer_focus_pending(ctx: &Context, drawer: Drawer) {
    ctx.data_mut(|data| {
        data.insert_temp(
            egui::Id::new(("workbench.drawer.focus_pending", drawer_owner(drawer))),
            true,
        );
    });
}

pub fn toolbar_outer_gap(viewport_width: f32) -> f32 {
    if viewport_width <= 560.0 { 2.0 } else { 5.0 }
}

pub fn run_control_label(app: &impl WorkbenchHost, layout: LayoutSpec) -> String {
    run_control_label_for(app.model(), layout)
}

/// [`run_control_label`] over the model it reads. Run says Run while a run
/// goes too: Stop stands beside it, as [`stop_control_label_for`] names it.
pub fn run_control_label_for(
    model: &crate::workbench::app_state::Model,
    layout: LayoutSpec,
) -> String {
    if layout.compact_shell && !reference_processes(model).is_empty() {
        format!(
            "Run · {}",
            model.sim_setup.reference_pvt.process.short_name()
        )
    } else {
        "Run".to_owned()
    }
}

/// What the Stop beside Run says while there is something to stop: a run, or
/// a run or check being prepared; nothing while there is none.
pub fn stop_control_label_for(
    model: &crate::workbench::app_state::Model,
    preparing: bool,
) -> Option<&'static str> {
    if preparing {
        Some("Stop")
    } else if model.simulation.cancellation_is_pending() {
        Some("Stopping…")
    } else if model.simulation.execution.has_active_execution() {
        Some("Stop")
    } else {
        None
    }
}

fn reserved_run_control_width(ui: &egui::Ui, app: &impl WorkbenchHost, layout: LayoutSpec) -> f32 {
    let label = run_control_label(app, layout);
    let t = Tokens::get(ui.ctx());
    let label_width = ui
        .painter()
        .layout_no_wrap(
            label,
            theme::sans(tokens::FS_2, FontWeight::SemiBold),
            t.color.text,
        )
        .size()
        .x;
    let primary_width = (42.0 + label_width).max(67.0);
    let menu_width = if layout.run_control_height >= 44.0 {
        44.0
    } else {
        25.0
    };
    // Stop beside Run while there is something to stop: its icon, its words
    // and the button's padding, and the gap between the two.
    let stop_width = stop_control_label_for(app.model(), app.run_preparing()).map_or(0.0, |stop| {
        let words = ui
            .painter()
            .layout_no_wrap(
                stop.to_owned(),
                theme::sans(tokens::FS_1, FontWeight::Regular),
                t.color.text,
            )
            .size()
            .x;
        words + 40.0 + TOOLBAR_CONTEXT_GAP
    });
    primary_width + menu_width + stop_width
}

/// Where the run controls' width, as they drew it in a layout like
/// `layout`, is kept from one frame to the next. What they draw depends on
/// which of them the layout shows and how tall it makes them, so each such
/// layout keeps its own.
fn run_controls_width_id(layout: LayoutSpec) -> egui::Id {
    egui::Id::new((
        "workbench.context_toolbar.run_controls_width",
        layout.show_run_config_selector,
        layout.run_control_height.to_bits(),
        layout.toolbar_control_height.to_bits(),
    ))
}

/// What the trailing group takes from the toolbar, the gap before it
/// included, when the run controls have drawn in this layout before: as
/// wide as they drew last frame, and the inspector's toggle beside them.
/// Before they have, nothing, and the toolbar keeps the room
/// [`trailing_controls_width`] reserves for them.
fn drawn_trailing_width(
    ui: &egui::Ui,
    layout: LayoutSpec,
    outer_gap: f32,
    show_simulation_context: bool,
) -> Option<f32> {
    if !show_simulation_context {
        return None;
    }
    let drawn = ui.data(|data| data.get_temp::<f32>(run_controls_width_id(layout)))?;
    let toggle = if layout.inspector_uses_drawer {
        panel_toggle_size(layout).x + TOOLBAR_CONTEXT_GAP
    } else {
        0.0
    };
    Some(drawn + toggle + outer_gap)
}

/// Keep how wide the run controls drew this frame, for the next frame's
/// tool lane. A width that changed asks for another frame, so the lane
/// follows at once and then holds still.
fn remember_run_controls_width(ui: &egui::Ui, layout: LayoutSpec, drawn: f32) {
    if drawn <= 0.0 {
        return;
    }
    let id = run_controls_width_id(layout);
    let kept = ui.data(|data| data.get_temp::<f32>(id));
    ui.data_mut(|data| data.insert_temp(id, drawn));
    if kept.is_none_or(|kept| (kept - drawn).abs() > 0.5) {
        ui.ctx().request_repaint();
    }
}

pub fn context_tools_width(
    available_width: f32,
    layout: LayoutSpec,
    right_padding: f32,
    outer_gap: f32,
    show_simulation_context: bool,
    run_width: f32,
) -> f32 {
    (available_width
        - trailing_controls_width(layout, outer_gap, show_simulation_context, run_width)
        - right_padding)
        .max(1.0)
}

pub fn trailing_controls_width(
    layout: LayoutSpec,
    outer_gap: f32,
    show_simulation_context: bool,
    run_width: f32,
) -> f32 {
    let mut width = 0.0;
    let mut controls: usize = 0;
    if show_simulation_context {
        width += run_width;
        controls += 1;
        if layout.show_run_config_selector {
            width += RUN_CONFIG_CHIP_MAX_WIDTH;
            controls += 1;
        }
    }
    if layout.inspector_uses_drawer {
        width += panel_toggle_size(layout).x;
        controls += 1;
    }
    width + (controls.saturating_sub(1) as f32 * TOOLBAR_CONTEXT_GAP) + outer_gap
}

fn workspace_tools(ui: &mut egui::Ui, app: &mut impl WorkbenchHost, layout: LayoutSpec) {
    let workspace = app.workbench().workspace;
    ui.data_mut(|data| {
        data.insert_temp(row_slots_id(), RowSlots::default());
    });
    let scope = app.toolbar_scope(workspace);
    app.contribute(Point::Toolbar(ToolbarSlot::Tools(scope), layout), ui);
    if !matches!(scope, ToolbarScope::NoProject) {
        workspace_focus_tool(ui, app, layout);
    }
}

/// The upgraded shell keeps focus mode at the end of every project toolbar,
/// independent of the active workspace's domain tools.
fn workspace_focus_tool(ui: &mut egui::Ui, app: &mut impl WorkbenchHost, layout: LayoutSpec) {
    context_separator(ui, layout);
    toolbar_icon_command_selected_as(
        ui,
        app,
        ids::TOGGLE_FOCUS_MODE,
        WorkbenchIcon::Focus,
        app.workbench().focus_mode,
        if app.workbench().focus_mode {
            "Restore workspace layout"
        } else {
            "Focus workspace"
        },
        layout,
    );
}

/// Render a canonical compact precision tool. The design mockup uses these
/// for all direct canvas transforms and placement modes.
pub fn toolbar_icon_command(
    ui: &mut egui::Ui,
    app: &mut impl WorkbenchHost,
    command: CommandKey,
    icon: WorkbenchIcon,
    layout: LayoutSpec,
) {
    toolbar_icon_command_selected(ui, app, command, icon, false, layout);
}

pub fn toolbar_icon_command_selected(
    ui: &mut egui::Ui,
    app: &mut impl WorkbenchHost,
    command: CommandKey,
    icon: WorkbenchIcon,
    selected: bool,
    layout: LayoutSpec,
) {
    toolbar_command(
        ui,
        app,
        command,
        layout,
        ToolbarCommandPresentation::Icon {
            icon,
            selected,
            label: None,
        },
    );
}

pub fn toolbar_icon_command_selected_as(
    ui: &mut egui::Ui,
    app: &mut impl WorkbenchHost,
    command: CommandKey,
    icon: WorkbenchIcon,
    selected: bool,
    label: &'static str,
    layout: LayoutSpec,
) {
    toolbar_command(
        ui,
        app,
        command,
        layout,
        ToolbarCommandPresentation::Icon {
            icon,
            selected,
            label: Some(label),
        },
    );
}

/// Render one explicitly labeled toolbar action. The design mockup reserves
/// this treatment for checks so its state-changing validation scope remains
/// visible without opening a menu.
pub fn toolbar_text_command(
    ui: &mut egui::Ui,
    app: &mut impl WorkbenchHost,
    command: CommandKey,
    icon: WorkbenchIcon,
    label: &'static str,
    layout: LayoutSpec,
) {
    toolbar_command(
        ui,
        app,
        command,
        layout,
        ToolbarCommandPresentation::Text { icon, label },
    );
}

/// Draw the tools a feature put on the toolbar, in order, each as a
/// labelled command.
pub fn feature_tools(
    ui: &mut egui::Ui,
    app: &mut impl WorkbenchHost,
    tools: &[ToolbarTool],
    layout: LayoutSpec,
) {
    for tool in tools {
        toolbar_text_command(ui, app, tool.key, tool.icon, tool.label, layout);
    }
}

/// The host lends a feature's context to a toolbar action of the feature's
/// that More tools carries out, as it lends it to a control's draw.
pub trait LendsToolbarRun<F: Feature> {
    fn carry_out(&mut self, run: ToolbarRun<F>);
}

/// A feature's toolbar action, set aside, is carried out in the feature's
/// context as the host lends it.
impl<H: LendsToolbarRun<F>, F: Feature> overflow::OverflowRun<H> for ToolbarAction<F> {
    fn run(&self, app: &mut H) {
        app.carry_out(self.run);
    }
}

/// Draw the toolbar `entries` a feature registered, in order: a tool as a
/// labelled command, an icon as an icon command, a separator between
/// groups, a control or an action in the slot the toolbar takes for it,
/// and the entries of an `Only` while its question holds. An action the row
/// has no slot for is set aside as the entry itself.
///
/// `ask` answers a question over the feature's reads (an icon's press, an
/// `Only`'s condition) as the host lends them; `control` lends the
/// feature's context to a control's or an action's draw.
pub fn feature_toolbar<H: WorkbenchHost + LendsToolbarRun<F>, F: Feature>(
    ui: &mut egui::Ui,
    app: &mut H,
    entries: &'static [ToolbarEntry<F>],
    layout: LayoutSpec,
    ask: fn(&H, ToolbarQuestion<F>) -> bool,
    control: fn(&mut H, &mut egui::Ui, ToolbarControlShow<F>, LayoutSpec),
) {
    for entry in entries {
        match entry {
            ToolbarEntry::Tool(tool) => {
                toolbar_text_command(ui, app, tool.key, tool.icon, tool.label, layout);
            }
            ToolbarEntry::Icon(icon) => {
                let presentation = icon_presentation(app, icon, ask);
                toolbar_command(ui, app, icon.key, layout, presentation);
            }
            ToolbarEntry::Separator => context_separator(ui, layout),
            ToolbarEntry::Control(drawn) => {
                let measure = DrawnWidth::of(ui, drawn, layout);
                if take_tool_slot(ui, layout, measure.predicted) {
                    control(app, ui, drawn.show, layout);
                    measure.remember(ui);
                } else if let Some(icon) = &drawn.overflow {
                    let presentation = icon_presentation(app, icon, ask);
                    overflow::set_aside(
                        ui,
                        overflow::OverflowTool::command(&*app, icon.key, presentation),
                    );
                }
            }
            ToolbarEntry::Action(action) => {
                let measure = DrawnWidth::of(ui, action, layout);
                if take_tool_slot(ui, layout, measure.predicted) {
                    control(app, ui, action.show, layout);
                    measure.remember(ui);
                } else {
                    let label = app.workbench().messages().text(action.label);
                    overflow::set_aside(ui, action_overflow::<H, F>(action, label));
                }
            }
            ToolbarEntry::Only(holds, nested) => {
                if ask(app, *holds) {
                    feature_toolbar(ui, app, nested, layout, ask, control);
                }
            }
        }
    }
}

/// What More tools lists in an action's place: its icon and `label`, as a
/// row that carries the action out in the feature's context.
fn action_overflow<H: LendsToolbarRun<F>, F: Feature>(
    action: &'static ToolbarAction<F>,
    label: String,
) -> overflow::OverflowTool<H> {
    overflow::OverflowTool {
        action: overflow::OverflowAction::Run(action),
        icon: action.icon,
        label,
        selected: false,
    }
}

/// How the toolbar draws `icon`: pressed as its own press answers, or as
/// its command's check mark where it has none.
fn icon_presentation<H: WorkbenchHost, F: Feature>(
    app: &H,
    icon: &ToolbarIcon<F>,
    ask: fn(&H, ToolbarQuestion<F>) -> bool,
) -> ToolbarCommandPresentation {
    let selected = match icon.pressed {
        Some(pressed) => ask(app, pressed),
        None => app.checked(icon.key) == Some(true),
    };
    ToolbarCommandPresentation::Icon {
        icon: icon.icon,
        selected,
        label: icon.label,
    }
}

#[derive(Clone, Copy)]
pub enum ToolbarCommandPresentation {
    Icon {
        icon: WorkbenchIcon,
        selected: bool,
        label: Option<&'static str>,
    },
    Text {
        icon: WorkbenchIcon,
        label: &'static str,
    },
}

fn toolbar_command(
    ui: &mut egui::Ui,
    app: &mut impl WorkbenchHost,
    command: CommandKey,
    layout: LayoutSpec,
    presentation: ToolbarCommandPresentation,
) {
    let availability = app.availability(command);
    if availability == CommandAvailability::Hidden {
        return;
    }
    let (icon, base_label, show_label, selected) = match presentation {
        ToolbarCommandPresentation::Icon {
            icon,
            selected,
            label,
        } => (icon, label.unwrap_or(app.label(command)), false, selected),
        ToolbarCommandPresentation::Text { icon, label } => {
            (icon, label, layout.toolbar_labels, false)
        }
    };
    let shortcut = app.shortcut_label(
        command,
        crate::workbench::app_state::session::shortcuts::runtime_command_platform(ui.ctx()),
        ui.ctx().os(),
    );
    // A labelled tool's button says only its verb, as every verb's does; its
    // name, which its hover gives and a screen reader reads, is the verb and
    // the key, as an icon's is.
    let label = if shortcut.is_empty() {
        base_label.to_owned()
    } else {
        format!("{base_label} ({shortcut})")
    };
    let enabled = availability == CommandAvailability::Available;
    let label_width = explicit_label_width(ui, base_label, selected);
    // A labelled tool with no room for its label shows its icon, which
    // carries the same command and the same tooltip.
    let show_label = show_label && fits_the_lane(ui, layout, label_width);
    let width = if show_label {
        label_width
    } else {
        toolbar_icon_button_size(layout).x
    };
    if !take_tool_slot(ui, layout, width) {
        overflow::set_aside(
            ui,
            overflow::OverflowTool::command(&*app, command, presentation),
        );
        return;
    }
    let response = ui.add_enabled_ui(enabled, |ui| {
        if show_label {
            labeled_icon_button_named(
                ui,
                icon,
                base_label,
                &label,
                selected,
                label_width,
                layout.toolbar_control_height,
            )
        } else {
            icon_button(ui, icon, &label, selected, toolbar_icon_button_size(layout))
        }
    });
    let response = match availability {
        CommandAvailability::Disabled(reason) => response.inner.on_disabled_hover_text(reason),
        CommandAvailability::Available | CommandAvailability::Hidden => response.inner,
    };
    if enabled && !shortcut.is_empty() {
        ui.ctx().accesskit_node_builder(response.id, |node| {
            node.set_keyboard_shortcut(shortcut.as_str());
        });
    }
    if response.clicked() {
        app.execute(command);
        // The keyboard goes back to the canvas for its single keys.
        response.surrender_focus();
        crate::workbench::app_state::session::shortcuts::return_engineering_canvas_focus(ui.ctx());
    }
}

fn row_slots_id() -> egui::Id {
    egui::Id::new("workbench.context_toolbar.row_slots")
}

fn context_lane_width_id() -> egui::Id {
    egui::Id::new("workbench.context_toolbar.lane_width")
}

/// What the row's tools have taken of the context lane this frame.
#[derive(Clone, Copy, Debug, Default)]
struct RowSlots {
    /// Slots taken, which a narrow row counts.
    taken: usize,
    /// A tool was set aside behind More tools. Every tool after it goes
    /// with it, so More tools lists them in the row's order.
    set_aside: bool,
    /// More tools is handing the room kept for it to the one tool set aside.
    handing_back: bool,
}

fn row_slots(ui: &egui::Ui) -> RowSlots {
    ui.data(|data| data.get_temp::<RowSlots>(row_slots_id()))
        .unwrap_or_default()
}

fn store_row_slots(ui: &egui::Ui, slots: RowSlots) {
    ui.data_mut(|data| data.insert_temp(row_slots_id(), slots));
}

/// Hand the room kept for More tools to the one tool set aside, which then
/// takes it in More tools' place.
fn hand_back_the_last_slot(ui: &egui::Ui) {
    let mut slots = row_slots(ui);
    slots.set_aside = false;
    slots.handing_back = true;
    store_row_slots(ui, slots);
}

/// Does a tool `width` wide fit in what is left of the context lane, with
/// room kept after it for More tools?
///
/// The lane ends where the run controls begin. A tool laid past that edge
/// is drawn under them, or cut off: at 1024 px the symbol row laid its grid
/// spacing, its placed preview and Focus workspace there, out of reach.
fn fits_the_lane(ui: &egui::Ui, layout: LayoutSpec, width: f32) -> bool {
    let Some(lane) = ui.data(|data| data.get_temp::<f32>(context_lane_width_id())) else {
        return true;
    };
    let more_tools = if row_slots(ui).handing_back {
        0.0
    } else {
        ui.spacing().item_spacing.x + toolbar_icon_button_size(layout).x
    };
    let used = ui.cursor().min.x - ui.min_rect().min.x;
    used + width + more_tools <= lane
}

/// Take room in the row for a tool `width` wide, at any window width. A
/// tool that gets none sets itself aside behind More tools, which keeps the
/// last room in the row, so every tool stays reachable; once one has, every
/// tool after it goes with it. A narrow row also counts its slots.
pub fn take_tool_slot(ui: &mut egui::Ui, layout: LayoutSpec, width: f32) -> bool {
    let mut slots = row_slots(ui);
    let granted = if slots.handing_back {
        true
    } else {
        !slots.set_aside
            && layout
                .toolbar_tool_limit
                .is_none_or(|limit| slots.taken + 1 < limit)
            && fits_the_lane(ui, layout, width)
    };
    slots.taken += 1;
    slots.set_aside |= !granted;
    store_row_slots(ui, slots);
    granted
}

/// The rule between two groups of the row's tools, where the row still
/// has room for it and for a tool after it. A narrow row draws none.
pub fn context_separator(ui: &mut egui::Ui, layout: LayoutSpec) {
    if layout.toolbar_tool_limit.is_some() {
        return;
    }
    let mut slots = row_slots(ui);
    if slots.set_aside {
        return;
    }
    if fits_the_lane(ui, layout, SEPARATOR_WIDTH) {
        separator(ui);
    } else {
        slots.set_aside = true;
        store_row_slots(ui, slots);
    }
}

/// The width a control or an action a feature draws itself takes in the
/// row: as wide as it was drawn last, an icon's width before it has been.
struct DrawnWidth {
    id: egui::Id,
    start: f32,
    predicted: f32,
}

impl DrawnWidth {
    fn of<T>(ui: &egui::Ui, entry: &'static T, layout: LayoutSpec) -> Self {
        let id = egui::Id::new((
            "workbench.context_toolbar.drawn_width",
            std::ptr::from_ref(entry) as usize,
        ));
        let predicted = ui
            .data(|data| data.get_temp::<f32>(id))
            .unwrap_or(toolbar_icon_button_size(layout).x);
        Self {
            id,
            start: ui.cursor().min.x,
            predicted,
        }
    }

    /// Remember how wide the entry was drawn. One drawn wider than it was
    /// taken for asks for another frame, which sets it aside if it does not
    /// fit.
    fn remember(self, ui: &egui::Ui) {
        let drawn = (ui.min_rect().max.x - self.start).max(0.0);
        ui.data_mut(|data| data.insert_temp(self.id, drawn));
        if drawn > self.predicted + 0.5 {
            ui.ctx().request_repaint();
        }
    }
}

pub fn pvt_temperature_label(
    celsius: f64,
    policy: crate::quantity::QuantityPresentationPolicy,
) -> String {
    policy
        .format_temperature(celsius + 273.15, 1)
        .replace(".0 ", " ")
        .replace('-', "−")
}

/// The processes a reference can name, fast to slow, as a corner table
/// orders them.
const REFERENCE_PROCESSES: [crate::product::ProcessCorner; 5] = [
    crate::product::ProcessCorner::FF,
    crate::product::ProcessCorner::FS,
    crate::product::ProcessCorner::TT,
    crate::product::ProcessCorner::SF,
    crate::product::ProcessCorner::SS,
];

/// The processes the reference offers, fast to slow: each one the run binds
/// its models at, and the current one, which stays offered whatever the run
/// makes of it. Empty where the process is no choice: no source the run
/// reads binds by it, a library's corners or a PDK's process contracts, and
/// the run binds at the current one.
///
/// What the run binds is read through the decision the run's own binding
/// takes, so the reference never offers a process the run refuses.
pub fn reference_processes(
    model: &crate::workbench::app_state::Model,
) -> Vec<crate::product::ProcessCorner> {
    let current = model.sim_setup.reference_pvt.process;
    let choice = model.technology_inputs().reference_process_choice();
    if !choice.selects() && choice.binds(current) {
        return Vec::new();
    }
    REFERENCE_PROCESSES
        .into_iter()
        .filter(|process| *process == current || choice.binds(*process))
        .collect()
}

/// The reference PVT as every control names it: the run chip's line, its
/// accessibility label, the Run control's and the prompt that confirms a
/// change. `TT · 27 °C`, or `27 °C` alone where the process is no choice,
/// [`reference_processes`] offering none.
pub fn reference_pvt_label(model: &crate::workbench::app_state::Model) -> String {
    let reference = model.sim_setup.reference_pvt;
    let temperature = pvt_temperature_label(
        reference.temperature_celsius,
        model.preferences.quantity_presentation_policy(),
    );
    if reference_processes(model).is_empty() {
        temperature
    } else {
        format!("{} \u{00b7} {temperature}", reference.process.short_name())
    }
}

/// How wide the rule between two groups of tools is.
const SEPARATOR_WIDTH: f32 = 11.0;

fn separator(ui: &mut egui::Ui) {
    let t = Tokens::get(ui.ctx());
    let (rect, _) = ui.allocate_exact_size(Vec2::new(SEPARATOR_WIDTH, 23.0), egui::Sense::hover());
    ui.painter().vline(
        rect.center().x,
        rect.y_range(),
        egui::Stroke::new(1.0, t.color.border),
    );
}

pub fn toolbar_icon_button_size(layout: LayoutSpec) -> Vec2 {
    if layout.toolbar_control_height >= 44.0 {
        Vec2::splat(44.0)
    } else {
        Vec2::new(30.0, 29.0)
    }
}

pub fn panel_toggle_size(layout: LayoutSpec) -> Vec2 {
    if layout.toolbar_control_height >= 44.0 {
        Vec2::splat(44.0)
    } else {
        Vec2::new(28.0, 27.0)
    }
}

/// How wide a labelled toolbar tool is: all of `label`, drawn `selected` or
/// not, in the font its button draws it in, past the icon, up to the widest
/// any text-bearing toolbar control grows, past which its label is clipped.
pub fn explicit_label_width(ui: &egui::Ui, label: &str, selected: bool) -> f32 {
    labeled_icon_button_width(ui, label, selected).min(LABELLED_TOOL_MAX_WIDTH)
}

/// The widest a labelled toolbar tool grows, as wide as the plan chip may.
const LABELLED_TOOL_MAX_WIDTH: f32 = RUN_CONFIG_CHIP_MAX_WIDTH;

#[cfg(test)]
mod tests {
    use super::*;
    use crate::state::pdk_config::PdkConfig;
    use crate::workbench::app_state::Model;
    use crate::workbench::framework::feature::harness::FeatureHarness;
    use crate::workbench::framework::feature::{Cx, FeatureRegistry, NoHandles};
    use crate::workbench::localization::MessageId;
    use crate::workbench::state::WorkbenchSession;

    /// A feature whose one action counts how often it was carried out.
    struct Counter;

    impl Feature for Counter {
        type State = u32;
        type Session = WorkbenchSession;
        type Handles = NoHandles;

        fn register(_registry: &mut FeatureRegistry<Self>) {}
    }

    impl LendsToolbarRun<Counter> for FeatureHarness<Counter> {
        fn carry_out(&mut self, run: ToolbarRun<Counter>) {
            run(&mut self.cx());
        }
    }

    fn count(cx: &mut Cx<'_, Counter>) {
        *cx.state += 1;
    }

    static COUNT: ToolbarAction<Counter> = ToolbarAction {
        show: |_, _, _| {},
        icon: WorkbenchIcon::Netlist,
        label: MessageId::CodeGeneratedNetlist,
        run: count,
    };

    /// An action the row has no slot for is listed with its own icon and
    /// label, never as the armed tool, and taking the row carries the action
    /// out in the feature's context, as the host lends it, each time. The
    /// row holds the registered entry itself, not a copy of it.
    #[test]
    fn an_action_set_aside_is_carried_out_in_the_features_context() {
        let mut harness = FeatureHarness::<Counter>::with_model(
            Model::session_start(PdkConfig::default(), None, |_| Err(Vec::new())),
            WorkbenchSession::default(),
        );
        let tool: overflow::OverflowTool<FeatureHarness<Counter>> =
            action_overflow(&COUNT, "Generated netlist".to_owned());
        assert_eq!(tool.icon, WorkbenchIcon::Netlist);
        assert_eq!(tool.label, "Generated netlist");
        assert!(!tool.selected);

        let overflow::OverflowAction::Run(carry_out) = tool.action else {
            panic!("an action is set aside as a row that runs it, not as a command");
        };
        assert!(std::ptr::addr_eq(carry_out, &COUNT));
        carry_out.run(&mut harness);
        assert_eq!(harness.state, 1);
        let overflow::OverflowAction::Run(carry_out) = tool.clone().action else {
            unreachable!();
        };
        carry_out.run(&mut harness);
        assert_eq!(harness.state, 2);
    }
}
