//! The Simulation page: what a new plan starts from, how much of the machine
//! one run may use, how many of a run's tasks solve at once, how many runs a
//! plan keeps, and how an imported deck is read.

use egui::Ui;

use crate::ui::theme::{self, FontWeight};
use crate::ui::tokens::{self, Tokens};
use crate::ui::widgets::select;
use crate::workbench::{ChoicePreference, ScalarPreference};

use super::super::preferences_shell::{
    control_width, searchable_row, section_heading, value_column,
};
use super::{PreferencesDialogs, choice_row, solver_threads_row};

/// The retention counts offered, smallest first. The shipped one is 20.
const RUNS_KEPT: [u32; 5] = [5, 10, 20, 50, 100];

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

/// How many runs a new plan keeps before it discards the oldest.
fn runs_kept_row(ui: &mut Ui, state: &mut PreferencesDialogs<'_>) {
    let labels = RUNS_KEPT.map(|count| format!("{count} runs")).to_vec();
    searchable_row(
        ui,
        "Runs kept",
        "Runs a new plan keeps before it drops the oldest. Baselines are always kept.",
        &["history", "retention", "datasets"],
        |ui| {
            value_column(ui, |ui| {
                // Shown as the count it is, so a stored count between two
                // of the offered ones is not misreported as its neighbour.
                let current = format!(
                    "{} runs",
                    state.model.preferences.scalar(ScalarPreference::RunsKept)
                );
                if let Some(selected) = select(
                    ui,
                    "preferences.simulation.runs-kept",
                    "Runs kept",
                    &current,
                    &labels,
                    control_width(ui),
                ) {
                    state
                        .model
                        .preferences
                        .set_scalar(ScalarPreference::RunsKept, RUNS_KEPT[selected])
                        .expect("every offered count is inside the preference domain");
                }
            });
        },
    );
}
