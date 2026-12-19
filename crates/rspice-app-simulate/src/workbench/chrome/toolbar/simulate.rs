//! The Verify toolbar, and the run controls at the toolbar's trailing edge:
//! Run with its menu, and Stop beside it while there is something to stop.

use egui::containers::menu::MenuButton;
use egui::{Align, Layout, Vec2};

use crate::state::command_catalog::CommandKey;
use crate::ui::icons::Icon;
use crate::ui::theme::{self, FontWeight};
use crate::ui::tokens::{self, Tokens};
use crate::ui::widgets::{Button, pressed_while_disabled};
use crate::workbench::app_state::Model;
use crate::workbench::design_system::WorkbenchIcon;
use crate::workbench::framework::workbench_host::WorkbenchHost;
use crate::workbench::layout::LayoutSpec;
use crate::workbench::simulate::commands::SimulateCommand;

use super::{reference_pvt_label, run_control_label_for, toolbar_icon_command};

/// Verify's specifications are its own first view, so the toolbar opens that
/// view rather than a second place to edit them.
pub fn verification_tools(ui: &mut egui::Ui, app: &mut impl WorkbenchHost, layout: LayoutSpec) {
    toolbar_icon_command(
        ui,
        app,
        SimulateCommand::Verify(crate::state::VerificationPage::Specifications).key(),
        WorkbenchIcon::Target,
        layout,
    );
}

/// What the run controls and the menu show and offer: whether a check is
/// preparing its run, Run with the menu's other entries and Stop, each with
/// why it is unavailable while it is.
pub(in crate::workbench) struct RunControls<'a> {
    pub(in crate::workbench) model: &'a Model,
    /// A check is preparing its run or building its decks.
    pub(in crate::workbench) checking: bool,
    /// A deck's run is being prepared.
    pub(in crate::workbench) preparing_deck: bool,
    /// The plan's run waits for Run anyway or Stop: it needs more memory
    /// than is free.
    pub(in crate::workbench) held_for_memory: bool,
    /// The plan's run waits for Run anyway or Stop: it may write more than
    /// its results drive has above the reserve.
    pub(in crate::workbench) held_for_disk: bool,
    /// Run, whether it runs the plan or a deck.
    pub(in crate::workbench) primary: RunEntry,
    /// Run enabled tests, its count of ticked tests in its label.
    pub(in crate::workbench) enabled_tests: RunEntry,
    pub(in crate::workbench) stop: RunEntry,
    pub(in crate::workbench) check: RunEntry,
    pub(in crate::workbench) options: RunEntry,
    /// The deck Run runs, by its file's name, when Run runs a deck rather
    /// than the plan: on the Netlist workspace the deck tab Run runs, and
    /// elsewhere the project's deck while the deck is its simulation.
    pub(in crate::workbench) deck: Option<String>,
    /// The newest kept run of the open test, by its name, whose setup
    /// Setup of this run reads.
    pub(in crate::workbench) last_run: Option<(crate::product::RunId, String)>,
}

/// One run command as the control or its menu offers it: what it is called,
/// whether it would run now and why not, and the shortcut the reader's
/// profile binds to it, or nothing.
pub(in crate::workbench) struct RunEntry {
    pub(in crate::workbench) key: CommandKey,
    pub(in crate::workbench) label: String,
    pub(in crate::workbench) enabled: bool,
    /// Why it will not run, read only while it is greyed: a press then
    /// says it.
    pub(in crate::workbench) refusal: Option<String>,
    pub(in crate::workbench) shortcut: String,
}

impl RunEntry {
    /// What a press asks for: the command, or why it is greyed.
    fn press(&self) -> RunPress {
        if self.enabled {
            RunPress::Command(self.key)
        } else {
            RunPress::Refused(
                self.refusal
                    .clone()
                    .unwrap_or_else(|| format!("{} is unavailable", self.label)),
            )
        }
    }
}

/// What a press of the run controls asked for: a command to raise, or why
/// the greyed control pressed cannot act now, for the status bar to say.
pub(in crate::workbench) enum RunPress {
    Command(CommandKey),
    Refused(String),
    /// Open Setup of this run on this run.
    RunSetup(crate::product::RunId),
}

/// Draw Run and its menu from `controls`, and Stop beside it while there is
/// something to stop. Returns what the reader pressed, for the caller to
/// answer.
pub(in crate::workbench) fn run_controls(
    ui: &mut egui::Ui,
    controls: &RunControls<'_>,
    layout: LayoutSpec,
) -> Option<RunPress> {
    let model = controls.model;
    // A check preparing its run or building its decks, a deck's run
    // being prepared, and a plan's run waiting for memory are stopped the way
    // a run is: Stop stands beside Run until they finish.
    let checking = controls.checking;
    let preparing =
        checking || controls.preparing_deck || controls.held_for_memory || controls.held_for_disk;
    let execution_active = model.simulation.execution.has_active_execution() || preparing;
    let cancellation_pending = model.simulation.cancellation_is_pending();
    let mut pressed = None;
    let icon = WorkbenchIcon::Run;
    let t = Tokens::get(ui.ctx());
    let radius = t.radius.round().clamp(0.0, u8::MAX as f32) as u8;
    // Run names the deck it runs where no deck chip beside it does, as the
    // compact Run names the sections it runs.
    let label = match &controls.deck {
        Some(deck) if !layout.show_run_config_selector => format!("Run \u{00b7} {deck}"),
        Some(_) => "Run".to_owned(),
        None => run_control_label_for(model, layout),
    };
    let label_width = ui
        .painter()
        .layout_no_wrap(
            label.clone(),
            theme::sans(tokens::FS_1, FontWeight::SemiBold),
            t.color.text,
        )
        .size()
        .x;
    let more_width = if layout.run_control_height >= 44.0 {
        44.0
    } else {
        25.0
    };
    let primary_width = (22.0 + 14.0 + 6.0 + label_width).max(67.0);
    let width = primary_width + more_width;
    ui.allocate_ui_with_layout(
        Vec2::new(width, layout.run_control_height),
        Layout::left_to_right(Align::Center),
        |ui| {
            ui.spacing_mut().item_spacing = Vec2::ZERO;
            let accessibility_label = if let Some(deck) = &controls.deck {
                format!("Run the deck {deck}")
            } else {
                format!("Run the test at {}", reference_pvt_label(model))
            };
            let shortcut = &controls.primary.shortcut;
            let accessibility_label = if shortcut.is_empty() {
                accessibility_label
            } else {
                format!("{accessibility_label} ({shortcut})")
            };
            let enabled = controls.primary.enabled;
            // An unavailable Run still answers a press, a touch included, by
            // saying why it will not run.
            let (rect, response) = ui.allocate_exact_size(
                Vec2::new(primary_width, layout.run_control_height),
                egui::Sense::click(),
            );
            response.widget_info(|| {
                egui::WidgetInfo::labeled(
                    egui::WidgetType::Button,
                    enabled && ui.is_enabled(),
                    &accessibility_label,
                )
            });
            if enabled && !shortcut.is_empty() {
                ui.ctx().accesskit_node_builder(response.id, |node| {
                    node.set_keyboard_shortcut(shortcut.as_str());
                });
            }
            // Run looks unavailable only while the last press is prepared; a
            // press then says why. While a run goes it stays lit: a press
            // waits behind the running run.
            let lit = enabled;
            let base_fill = if lit {
                t.color.accent
            } else {
                t.color.bg_inset
            };
            let fill = if lit && response.hovered() {
                brighten_srgb(base_fill, 1.06)
            } else {
                base_fill
            };
            let ink = if lit {
                t.color.accent_ink
            } else {
                t.color.text_faint
            };
            ui.painter().rect_filled(
                rect,
                egui::CornerRadius {
                    nw: radius,
                    sw: radius,
                    ne: 0,
                    se: 0,
                },
                fill,
            );
            icon.paint(
                ui.painter(),
                egui::Rect::from_center_size(
                    egui::Pos2::new(rect.left() + 16.0, rect.center().y),
                    Vec2::splat(14.0),
                ),
                ink,
            );
            ui.painter().text(
                egui::Pos2::new(rect.left() + 30.0, rect.center().y),
                egui::Align2::LEFT_CENTER,
                &label,
                // The mockup run control inherits the 12 px application body type.
                theme::sans(tokens::FS_1, FontWeight::SemiBold),
                ink,
            );
            theme::paint_focus_ring_outset(ui, &response, rect);
            if response.clicked() {
                pressed = Some(controls.primary.press());
            }
            if enabled {
                response.clone().on_hover_text(&accessibility_label);
            }
            if !enabled && let Some(reason) = &controls.primary.refusal {
                response.on_hover_text(reason);
            }

            let (more_response, _) = ui
                .scope(|ui| {
                    ui.spacing_mut().button_padding = Vec2::ZERO;
                    // As tall as Run beside it, under a finger too.
                    ui.spacing_mut().interact_size.y = layout.run_control_height;
                    MenuButton::from_button(
                        egui::Button::new("")
                            .frame(false)
                            .min_size(Vec2::new(more_width, layout.run_control_height)),
                    )
                    .ui(ui, |ui| {
                        ui.set_min_width(210.0);
                        ui.spacing_mut().item_spacing.y = 0.0;
                        // A deck runs alone: the enabled tests are tests.
                        let enabled_tests =
                            controls.deck.is_none().then_some(&controls.enabled_tests);
                        // What runs, then what checks or stops a run.
                        for entry in [Some(&controls.primary), enabled_tests]
                            .into_iter()
                            .flatten()
                        {
                            pressed = run_menu_item(ui, entry).or(pressed.take());
                        }
                        ui.separator();
                        for entry in [&controls.check, &controls.stop] {
                            pressed = run_menu_item(ui, entry).or(pressed.take());
                        }
                        // The plan's options are no deck's: a deck states
                        // its own, on its `.options` cards.
                        if controls.deck.is_none() {
                            ui.separator();
                            pressed = run_menu_item(ui, &controls.options).or(pressed.take());
                            pressed =
                                run_setup_item(ui, controls.last_run.as_ref()).or(pressed.take());
                        }
                    })
                })
                .inner;
            more_response.widget_info(|| {
                egui::WidgetInfo::labeled(
                    egui::WidgetType::Button,
                    ui.is_enabled(),
                    "More run commands",
                )
            });
            let more_fill = if more_response.hovered() {
                brighten_srgb(base_fill, 1.06)
            } else {
                base_fill
            };
            ui.painter().rect_filled(
                more_response.rect,
                egui::CornerRadius {
                    nw: 0,
                    sw: 0,
                    ne: radius,
                    se: radius,
                },
                more_fill,
            );
            ui.painter().vline(
                more_response.rect.left(),
                more_response.rect.y_range().shrink(5.0),
                egui::Stroke::new(1.0, ink.gamma_multiply(0.28)),
            );
            WorkbenchIcon::ChevronDown.paint(
                ui.painter(),
                egui::Rect::from_center_size(more_response.rect.center(), Vec2::splat(12.0)),
                ink,
            );
            theme::paint_focus_ring_outset(ui, &more_response, more_response.rect);
        },
    );
    // Stop, the kit's bordered button a control tall, beside the one yellow
    // control while a run, a check or a held run goes. The trailing group is
    // laid right to left, so drawn after Run it stands on Run's left.
    if execution_active {
        let stop_label = if cancellation_pending {
            "Stopping\u{2026}"
        } else {
            "Stop"
        };
        let stop_accessibility = if checking {
            "Stop the check"
        } else if controls.preparing_deck {
            "Stop preparing the deck's run"
        } else if controls.held_for_memory {
            "Stop the run waiting for memory"
        } else if controls.held_for_disk {
            "Stop the run waiting for disk space"
        } else if cancellation_pending {
            "Simulation cancellation in progress"
        } else {
            "Stop active simulation"
        };
        let stop = Button::new(stop_label)
            .icon(Icon::Stop)
            .min_height(layout.run_control_height)
            .enabled(controls.stop.enabled && !cancellation_pending)
            .accessible_label(stop_accessibility)
            .show(ui);
        if stop.clicked() {
            pressed = Some(RunPress::Command(controls.stop.key));
        } else if pressed_while_disabled(ui, &stop) {
            // Greyed while the run already stops, or while it cannot be
            // stopped: a press says which.
            pressed = Some(RunPress::Refused(
                controls
                    .stop
                    .refusal
                    .clone()
                    .filter(|_| !controls.stop.enabled)
                    .unwrap_or_else(|| "the run is already stopping".to_owned()),
            ));
        }
    }
    pressed
}

/// The run menu's Setup of the last run, naming the open test's newest
/// kept run, `last`. Returns the run to open when the reader pressed it, or,
/// pressed while greyed, why it will not open.
fn run_setup_item(
    ui: &mut egui::Ui,
    last: Option<&(crate::product::RunId, String)>,
) -> Option<RunPress> {
    const NONE_KEPT: &str = "No run of this test is kept.";
    let label = last.map_or_else(
        || "Setup of the last run\u{2026}".to_owned(),
        |(_, name)| format!("Setup of {name}\u{2026}"),
    );
    let response = ui.add_enabled(last.is_some(), egui::Button::new(label).frame(false));
    let response = response.on_disabled_hover_text(NONE_KEPT);
    let pressed = if response.clicked() {
        last.map(|(run, _)| RunPress::RunSetup(*run))
    } else if pressed_while_disabled(ui, &response) {
        Some(RunPress::Refused(NONE_KEPT.to_owned()))
    } else {
        None
    };
    if pressed.is_some() {
        ui.close();
    }
    pressed
}

/// One entry of the run menu, its key in the shortcut column as every menu
/// sets it. Returns what the reader's press asked for: the command, or, on a
/// greyed entry, why it will not run.
fn run_menu_item(ui: &mut egui::Ui, entry: &RunEntry) -> Option<RunPress> {
    let shortcut = &entry.shortcut;
    let response = ui.add_enabled(
        entry.enabled,
        egui::Button::new(entry.label.as_str())
            .shortcut_text(shortcut.as_str())
            .frame(false),
    );
    ui.ctx().accesskit_node_builder(response.id, |node| {
        node.set_label(entry.label.as_str());
        if entry.enabled && !shortcut.is_empty() {
            node.set_keyboard_shortcut(shortcut.as_str());
        }
        if let Some(reason) = entry.refusal.as_deref().filter(|_| !entry.enabled) {
            node.set_description(reason);
        }
    });
    let pressed =
        (response.clicked() || pressed_while_disabled(ui, &response)).then(|| entry.press());
    if pressed.is_some() {
        ui.close();
    }
    pressed
}

fn brighten_srgb(color: egui::Color32, factor: f32) -> egui::Color32 {
    let channel = |value: u8| (f32::from(value) * factor).round().clamp(0.0, 255.0) as u8;
    egui::Color32::from_rgba_unmultiplied(
        channel(color.r()),
        channel(color.g()),
        channel(color.b()),
        color.a(),
    )
}
