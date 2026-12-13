//! The tools the toolbar's row has no room for, behind one More tools button.
//!
//! The row ends where the run controls begin, at every window width. A row
//! used to keep the tools it had slots for and drop the rest, so a phone had
//! no button for Draw wire, Undo or Redo, and at 1024 px the symbol row laid
//! its last tools under the run controls. Now the last room in the row is
//! kept for More tools, which lists every tool the row could not show, in
//! toolbar order, each two clicks away. When only one tool is left over, it
//! takes that room itself.

use egui::{Popup, Rect, Sense, Vec2};

use super::ToolbarCommandPresentation;
use crate::state::command_catalog::CommandKey;
use crate::ui::panels::{WorkbenchIcon, icon_button};
use crate::ui::theme::{self, FontWeight};
use crate::ui::tokens::{self, Tokens};
use crate::workbench::framework::command_registry::CommandAvailability;
use crate::workbench::framework::workbench_host::WorkbenchHost;
use crate::workbench::layout::LayoutSpec;

/// A command the row had no slot for this frame.
#[derive(Clone)]
pub struct OverflowTool {
    pub command: CommandKey,
    /// The way the row draws the command.
    pub presentation: ToolbarCommandPresentation,
    pub icon: WorkbenchIcon,
    pub label: String,
    pub selected: bool,
}

impl OverflowTool {
    pub fn command(
        host: &impl WorkbenchHost,
        command: CommandKey,
        presentation: ToolbarCommandPresentation,
    ) -> Self {
        let (icon, label, selected) = match presentation {
            ToolbarCommandPresentation::Icon {
                icon,
                selected,
                label,
            } => (icon, label.unwrap_or(host.label(command)), selected),
            ToolbarCommandPresentation::Text { icon, label } => (icon, label, false),
        };
        Self {
            command,
            presentation,
            icon,
            label: label.to_owned(),
            selected,
        }
    }

    fn availability(&self, app: &impl WorkbenchHost) -> CommandAvailability {
        app.availability(self.command)
    }
}

fn overflow_id() -> egui::Id {
    egui::Id::new("workbench.context_toolbar.overflow_tools")
}

/// Start a frame's toolbar with nothing set aside.
pub fn reset(ui: &egui::Ui) {
    ui.data_mut(|data| data.remove::<Vec<OverflowTool>>(overflow_id()));
}

/// Set aside a tool the row had no slot for.
pub fn set_aside(ui: &egui::Ui, tool: OverflowTool) {
    ui.data_mut(|data| {
        data.get_temp_mut_or_default::<Vec<OverflowTool>>(overflow_id())
            .push(tool);
    });
}

/// The last slot: More tools when the row set two or more tools aside this
/// frame, the one tool itself when it set one aside, nothing otherwise.
pub fn more_tools<H: WorkbenchHost>(ui: &mut egui::Ui, app: &mut H, layout: LayoutSpec) {
    let tools = ui
        .data_mut(|data| data.remove_temp::<Vec<OverflowTool>>(overflow_id()))
        .unwrap_or_default();
    if let [tool] = &tools[..] {
        // Hand the room kept for More tools back to the row.
        super::hand_back_the_last_slot(ui);
        super::toolbar_command(ui, app, tool.command, layout, tool.presentation);
        return;
    }
    if tools.is_empty() {
        return;
    }
    let popup_id = ui.id().with("more-tools");
    let open = Popup::is_id_open(ui.ctx(), popup_id);
    let size = super::toolbar_icon_button_size(layout);
    let response = icon_button(ui, WorkbenchIcon::More, "More tools", open, size);
    let row_height = 28.0;
    crate::ui::widgets::menu_popup(&response).id(popup_id).width(240.0).show(|ui| {
        ui.spacing_mut().item_spacing = Vec2::ZERO;
        for tool in &tools {
            if tool_row(ui, app, tool, row_height) {
                app.execute(tool.command);
                crate::workbench::app_state::session::shortcuts::return_engineering_canvas_focus(
                    ui.ctx(),
                );
                ui.close();
            }
        }
    });
}

/// One set-aside tool: its icon and label, accented when it is the armed
/// tool. Returns whether it was taken.
fn tool_row<H: WorkbenchHost>(
    ui: &mut egui::Ui,
    app: &H,
    tool: &OverflowTool,
    height: f32,
) -> bool {
    let t = Tokens::get(ui.ctx());
    let availability = tool.availability(app);
    let enabled = availability == CommandAvailability::Available;
    let (rect, response) = ui.allocate_exact_size(
        Vec2::new(ui.available_width(), height),
        if enabled {
            Sense::click()
        } else {
            Sense::hover()
        },
    );
    response.widget_info(|| {
        egui::WidgetInfo::selected(
            egui::WidgetType::Button,
            enabled,
            tool.selected,
            &tool.label,
        )
    });
    if enabled && (response.hovered() || response.is_pointer_button_down_on()) {
        ui.painter().rect_filled(rect, t.radius, t.color.bg_hover);
    }
    let ink = if !enabled {
        t.color.text_faint
    } else if tool.selected {
        t.color.accent
    } else {
        t.color.text
    };
    let icon = Rect::from_center_size(
        egui::pos2(rect.left() + 10.0 + 8.0, rect.center().y),
        Vec2::splat(16.0),
    );
    tool.icon.paint(ui.painter(), icon, ink);
    ui.painter().text(
        egui::pos2(icon.right() + 10.0, rect.center().y),
        egui::Align2::LEFT_CENTER,
        &tool.label,
        theme::sans(tokens::FS_1, FontWeight::Regular),
        if enabled {
            t.color.text
        } else {
            t.color.text_faint
        },
    );
    // An available row is a keyboard stop: Tab and the arrows reach it and
    // Enter takes it. A press never gives it focus, so only the keyboard
    // frames it.
    theme::paint_focus_ring(ui, &response, rect);
    let response = match availability {
        CommandAvailability::Disabled(reason) => response.on_disabled_hover_text(reason),
        CommandAvailability::Available | CommandAvailability::Hidden => response,
    };
    enabled && response.clicked()
}
