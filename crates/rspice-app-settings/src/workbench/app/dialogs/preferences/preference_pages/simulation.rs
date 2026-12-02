//! The Simulation page: what a new plan starts from, how much of the machine
//! one run may use, how many of a run's tasks solve at once, what a project
//! keeps of its runs unless it says otherwise, and the free space a run
//! leaves on the drive its results go to.

use egui::Ui;

use crate::ui::theme::{self, FontWeight};
use crate::ui::tokens::{self, Tokens};
use crate::workbench::{ChoicePreference, ScalarPreference};
use rspice_app_state::workbench::preferences::{MOST_RUNS_KEPT, mib_text, parse_mib};

use super::super::preferences_shell::{
    control_width, searchable_row, section_heading, value_column,
};
use super::{NUMERIC_FIELD_WIDTH, PreferencesDialogs, choice_row, solver_threads_row};

pub(super) fn page(ui: &mut Ui, state: &mut PreferencesDialogs<'_>) {
    section_heading(ui, "Solver");
    choice_row(
        ui,
        state,
        ChoicePreference::DefaultSolverPreset,
        "Default solver preset",
        "Every new simulation plan starts from this preset.",
        &["Balanced", "Fast", "Accurate", "Robust"],
    );
    solver_threads_row(ui, state);

    section_heading(ui, "Runs");
    simultaneous_tasks_row(ui, state);
    runs_kept_row(ui, state);
    disk_per_run_row(ui, state);
    disk_reserve_row(ui, state);
}

/// The cores of the machine the app runs on; one in a browser, which asks
/// no thread of std.
fn cores() -> usize {
    #[cfg(target_arch = "wasm32")]
    {
        1
    }
    #[cfg(not(target_arch = "wasm32"))]
    {
        std::thread::available_parallelism().map_or(1, std::num::NonZeroUsize::get)
    }
}

/// How many of a run's tasks solve at once: Auto, as many as the machine's
/// cores and memory allow, or at most the number given. A browser runs one
/// task at a time, which the row says in place of a number.
fn simultaneous_tasks_row(ui: &mut Ui, state: &mut PreferencesDialogs<'_>) {
    let cores = cores();
    let help = if cfg!(target_arch = "wasm32") {
        "Tasks of one run solved at once.".to_owned()
    } else {
        format!(
            "Tasks of one run solved at once. Auto runs up to {cores}, one a core, fewer when memory is short."
        )
    };
    searchable_row(
        ui,
        "Simultaneous tasks",
        &help,
        &["parallel", "jobs", "corners", "cores"],
        |ui| {
            value_column(ui, |ui| {
                if cfg!(target_arch = "wasm32") {
                    let t = Tokens::get(ui.ctx());
                    ui.label(
                        egui::RichText::new("The browser runs one task at a time")
                            .font(theme::sans(tokens::FS_0, FontWeight::Regular))
                            .color(t.color.text_dim),
                    );
                    return;
                }
                let mut value = state
                    .model
                    .preferences
                    .scalar(ScalarPreference::SimultaneousTasks);
                let response = ui.add_sized(
                    [
                        super::NUMERIC_FIELD_WIDTH.min(control_width(ui)),
                        Tokens::get(ui.ctx()).metrics.ctl_h,
                    ],
                    egui::DragValue::new(&mut value)
                        .range(0..=u32::try_from(cores).unwrap_or(u32::MAX))
                        .speed(1.0)
                        .custom_formatter(|value, _| {
                            if value < 1.0 {
                                "Auto".to_owned()
                            } else {
                                format!("{value:.0}")
                            }
                        }),
                );
                response.widget_info(|| {
                    egui::WidgetInfo::labeled(
                        egui::WidgetType::DragValue,
                        true,
                        "Simultaneous tasks",
                    )
                });
                if response.changed() {
                    state
                        .model
                        .preferences
                        .set_scalar(ScalarPreference::SimultaneousTasks, value)
                        .expect("the detected core count is inside the preference domain");
                }
            });
        },
    );
}

/// How many runs a plan keeps before it drops the oldest, in a project that
/// sets no count of its own.
fn runs_kept_row(ui: &mut Ui, state: &mut PreferencesDialogs<'_>) {
    searchable_row(
        ui,
        "Runs kept",
        "Runs a plan keeps before it drops the oldest, unless the project sets its own in \
         the Save panel. Baselines are always kept.",
        &["history", "retention", "datasets"],
        |ui| {
            value_column(ui, |ui| {
                let mut value = state.model.preferences.scalar(ScalarPreference::RunsKept);
                let response = ui.add_sized(
                    [
                        NUMERIC_FIELD_WIDTH.min(control_width(ui)),
                        Tokens::get(ui.ctx()).metrics.ctl_h,
                    ],
                    egui::DragValue::new(&mut value)
                        .range(1..=MOST_RUNS_KEPT)
                        .speed(0.25),
                );
                response.widget_info(|| {
                    egui::WidgetInfo::labeled(egui::WidgetType::DragValue, true, "Runs kept")
                });
                if response.changed() {
                    state
                        .model
                        .preferences
                        .set_scalar(ScalarPreference::RunsKept, value)
                        .expect("the field holds the count inside the preference domain");
                }
            });
        },
    );
}

/// The cap on a run's disk in a project that sets none of its own: empty,
/// "No cap" stands in it, faint.
fn disk_per_run_row(ui: &mut Ui, state: &mut PreferencesDialogs<'_>) {
    searchable_row(
        ui,
        "Disk per run",
        "The most one run's saved outputs may take. Left empty, a run takes what its drive \
         has above the reserve, unless the project sets its own cap in the Save panel.",
        &["storage", "budget", "size", "cap", "limit"],
        |ui| {
            value_column(ui, |ui| {
                let shown = state
                    .model
                    .preferences
                    .disk_per_run_cap()
                    .map(|bytes| mib_text((bytes >> 20) as f64))
                    .unwrap_or_default();
                let Some(typed) = cap_field(ui, &shown) else {
                    return;
                };
                let mib = if typed.is_empty() {
                    Some(0)
                } else {
                    parse_mib(&typed)
                        .map(f64::round)
                        .filter(|mib| (1.0..=f64::from(u32::MAX)).contains(mib))
                        .map(|mib| mib as u32)
                };
                if let Some(mib) = mib {
                    state
                        .model
                        .preferences
                        .set_scalar(ScalarPreference::DiskPerRunMib, mib)
                        .expect("the field holds the size inside the preference domain");
                }
            });
        },
    );
}

/// The Disk per run field: a size, or empty with "No cap" faint in it, drawn
/// as the page's dragged figures are, so it reads as one of them. What was
/// typed, once the reader leaves it changed or presses Enter: `""` when it
/// was emptied. Escape leaves it as it was.
fn cap_field(ui: &mut Ui, shown: &str) -> Option<String> {
    let id = egui::Id::new("preferences.simulation.disk-per-run");
    let draft = id.with("typed");
    let mut text = if ui.memory(|memory| memory.has_focus(id)) {
        ui.data(|data| data.get_temp::<String>(draft))
            .unwrap_or_else(|| shown.to_owned())
    } else {
        ui.data_mut(|data| data.remove::<String>(draft));
        shown.to_owned()
    };
    let t = Tokens::get(ui.ctx());
    let response = ui.add_sized(
        [NUMERIC_FIELD_WIDTH.min(control_width(ui)), t.metrics.ctl_h],
        egui::TextEdit::singleline(&mut text)
            .id(id)
            .font(theme::field_mono())
            .text_color(t.color.text_dim)
            .background_color(t.color.bg_panel)
            .horizontal_align(egui::Align::Center)
            .vertical_align(egui::Align::Center),
    );
    // The placeholder centred, as the figures above and below it are; a
    // text field's own hint stands at its left.
    if text.is_empty() && !response.has_focus() {
        ui.painter().text(
            response.rect.center(),
            egui::Align2::CENTER_CENTER,
            "No cap",
            theme::field_mono(),
            t.color.text_faint,
        );
    }
    ui.ctx().accesskit_node_builder(response.id, |node| {
        node.set_label("Disk per run");
        node.set_placeholder("No cap");
    });
    if response.has_focus() {
        ui.data_mut(|data| data.insert_temp(draft, text.clone()));
    }
    if !response.lost_focus() {
        return None;
    }
    ui.data_mut(|data| data.remove::<String>(draft));
    let (escaped, entered) = ui.input(|input| {
        (
            input.key_pressed(egui::Key::Escape),
            input.key_pressed(egui::Key::Enter),
        )
    });
    let typed = text.trim();
    (!escaped && (typed != shown || entered)).then(|| typed.to_owned())
}

/// The free space a run leaves on the drive its results go to: a run that
/// reaches it pauses until there is room again.
fn disk_reserve_row(ui: &mut Ui, state: &mut PreferencesDialogs<'_>) {
    searchable_row(
        ui,
        "Disk reserve",
        "The free space a run leaves on the drive its results go to. A run that reaches it \
         pauses until you free some space.",
        &["storage", "space", "free", "drive", "pause"],
        |ui| {
            value_column(ui, |ui| {
                size_field(
                    ui,
                    state,
                    ScalarPreference::DiskReserveMib,
                    "Disk reserve",
                    0,
                );
            });
        },
    );
}

/// A size held in MiB, typed or dragged as the page's numeric fields are, from
/// `least` MiB.
fn size_field(
    ui: &mut Ui,
    state: &mut PreferencesDialogs<'_>,
    key: ScalarPreference,
    label: &'static str,
    least: u32,
) {
    let mut mib = state.model.preferences.scalar(key);
    let response = ui.add_sized(
        [
            NUMERIC_FIELD_WIDTH.min(control_width(ui)),
            Tokens::get(ui.ctx()).metrics.ctl_h,
        ],
        egui::DragValue::new(&mut mib)
            .range(least..=u32::MAX)
            .speed(16.0)
            .custom_formatter(|mib, _| mib_text(mib))
            .custom_parser(parse_mib),
    );
    response.widget_info(|| egui::WidgetInfo::labeled(egui::WidgetType::DragValue, true, label));
    if response.changed() {
        state
            .model
            .preferences
            .set_scalar(key, mib)
            .expect("the field holds the size inside the preference domain");
    }
}
