//! The Simulation page: what a new plan starts from, how much of the machine
//! one run may use, how many of a run's tasks solve at once, what a project
//! keeps of its runs unless it says otherwise, the folder their results go
//! to, and the free space a run leaves on its drive.

#[cfg(not(target_arch = "wasm32"))]
use std::{
    path::PathBuf,
    sync::{Arc, Mutex, PoisonError},
};

use egui::Ui;

use crate::ui::theme::{self, FontWeight};
use crate::ui::tokens::{self, Tokens};
#[cfg(not(target_arch = "wasm32"))]
use crate::ui::widgets::{Button, text_field};
use crate::ui::widgets::{SizeEdit, SizeField};
#[cfg(not(target_arch = "wasm32"))]
use crate::workbench::FolderListPreference;
use crate::workbench::{ChoicePreference, ScalarPreference};
use rspice_app_state::workbench::preferences::MOST_RUNS_KEPT;

use super::super::preferences_shell::{
    control_width, refusable_row, searchable_row, section_heading, value_column,
};
use super::{NUMERIC_FIELD_WIDTH, PreferencesDialogs, choice_row, solver_threads_row};

pub fn page(ui: &mut Ui, state: &mut PreferencesDialogs<'_>) {
    section_heading(ui, "Solver");
    choice_row(
        ui,
        state,
        ChoicePreference::DefaultSolverPreset,
        "Default solver preset",
        "Every new test starts from this preset.",
        &["Balanced", "Fast", "Accurate", "Robust"],
    );
    solver_threads_row(ui, state);

    section_heading(ui, "Runs");
    simultaneous_tasks_row(ui, state);
    runs_kept_row(ui, state);
    #[cfg(not(target_arch = "wasm32"))]
    results_folder_row(ui, state);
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
        "Runs a test keeps before it drops the oldest, unless the project sets its own in \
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

/// What the results folder's field holds between frames: the text typed into
/// it, the folder being tried, and why the last one was refused.
#[cfg(not(target_arch = "wasm32"))]
#[derive(Clone, Default)]
struct FolderDraft {
    text: Option<String>,
    trial: Option<(PathBuf, TrialAnswer)>,
    refusal: Option<String>,
}

/// Whether a folder took a file, once the thread that tried it knows.
#[cfg(not(target_arch = "wasm32"))]
type TrialAnswer = Arc<Mutex<Option<Result<(), String>>>>;

/// Where runs write their results: empty, the user's cache folder stands in
/// it, faint. A folder is tried before it is kept, on a thread of its own,
/// since a share out of reach can take seconds to answer; one that nothing can
/// be written to is refused with the reason, and the folder that was stays.
#[cfg(not(target_arch = "wasm32"))]
fn results_folder_row(ui: &mut Ui, state: &mut PreferencesDialogs<'_>) {
    const KEY: FolderListPreference = FolderListPreference::ResultsFolder;
    let id = egui::Id::new("preferences.simulation.results-folder");
    let mut draft = ui
        .data(|data| data.get_temp::<FolderDraft>(id))
        .unwrap_or_default();
    let answer = draft
        .trial
        .as_ref()
        .and_then(|(_, answer)| answer.lock().unwrap_or_else(PoisonError::into_inner).take());
    if let Some(answer) = answer
        && let Some((folder, _)) = draft.trial.take()
    {
        let kept = answer.and_then(|()| {
            state
                .model
                .preferences
                .set_folders(KEY, vec![folder])
                .map_err(str::to_owned)
        });
        match kept {
            Ok(()) => draft.text = None,
            Err(reason) => {
                draft.refusal = Some(format!("Results cannot be written there: {reason}."));
            }
        }
    }
    let refusal = draft.refusal.clone();
    refusable_row(
        ui,
        "Results folder",
        "Where runs write their results, from the next run on. Left empty, they go to your own \
         cache folder.",
        refusal.as_deref(),
        &["storage", "drive", "disk", "temporary", "cache", "path"],
        |ui| {
            value_column(ui, |ui| {
                let height = Tokens::get(ui.ctx()).metrics.ctl_h;
                let kept = state
                    .model
                    .preferences
                    .results_folder()
                    .map(|folder| folder.display().to_string())
                    .unwrap_or_default();
                let mut text = draft.text.clone().unwrap_or_else(|| kept.clone());
                let mut named = None;
                ui.horizontal(|ui| {
                    ui.spacing_mut().item_spacing.x = tokens::SP_3;
                    let browse = Button::new("Browse\u{2026}").min_height(height);
                    let width =
                        control_width(ui) - browse.measured_width(ui) - ui.spacing().item_spacing.x;
                    let field = text_field(
                        ui,
                        egui::TextEdit::singleline(&mut text)
                            .font(theme::field_mono())
                            .margin(egui::Margin::symmetric(tokens::FIELD_TEXT_INSET as i8, 4))
                            .hint_text("Your cache folder"),
                        width.max(0.0),
                    );
                    // The hint is gone once a folder is named, so a screen
                    // reader is told what the field holds by its own label.
                    ui.ctx().accesskit_node_builder(field.id, |node| {
                        node.set_label("Results folder");
                    });
                    if field.changed() {
                        draft.text = Some(text.clone());
                        draft.refusal = None;
                    }
                    if field.lost_focus() && draft.text.is_some() {
                        named = Some(text.trim().to_owned());
                    }
                    if browse.show(ui).clicked()
                        && let Some(picked) = crate::io::native_window::FileDialog::new()
                            .set_title("Choose the results folder")
                            .pick_folder()
                    {
                        named = Some(picked.display().to_string());
                    }
                });
                let Some(named) = named else {
                    return;
                };
                draft.refusal = None;
                draft.trial = None;
                if named == kept {
                    draft.text = None;
                } else if named.is_empty() {
                    draft.text = None;
                    state.model.preferences.restore_folder_defaults(&[KEY]);
                } else if !std::path::Path::new(&named).is_absolute() {
                    draft.refusal = Some("Name the results folder by its full path.".to_owned());
                    draft.text = Some(named);
                } else {
                    let folder = PathBuf::from(&named);
                    draft.text = Some(named);
                    draft.trial = Some((folder.clone(), try_folder(ui.ctx(), folder)));
                }
            });
        },
    );
    ui.data_mut(|data| data.insert_temp(id, draft));
}

/// Try on a thread of its own whether results can be written to `folder`,
/// and draw the page again once it is known.
#[cfg(not(target_arch = "wasm32"))]
fn try_folder(ctx: &egui::Context, folder: PathBuf) -> TrialAnswer {
    let answer = TrialAnswer::default();
    let (told, ctx) = (Arc::clone(&answer), ctx.clone());
    std::thread::spawn(move || {
        let tried = crate::workbench::UserPreferences::try_results_folder(&folder);
        *told.lock().unwrap_or_else(PoisonError::into_inner) = Some(tried);
        ctx.request_repaint();
    });
    answer
}

/// A MiB, the grain the page's sizes are held in.
const MIB: u64 = 1 << 20;

/// The cap on a run's disk in a project that sets none of its own: empty,
/// "No cap" stands in it, faint.
fn disk_per_run_row(ui: &mut Ui, state: &mut PreferencesDialogs<'_>) {
    let id = egui::Id::new("preferences.simulation.disk-per-run");
    let cap = state.model.preferences.disk_per_run_cap();
    let refusal = SizeField::refusal(ui.ctx(), id, cap);
    refusable_row(
        ui,
        "Disk per run",
        "The most one run's saved outputs may take. Left empty, a run takes what its drive \
         has above the reserve, unless the project sets its own cap in the Save panel.",
        refusal.as_deref(),
        &["storage", "budget", "size", "cap", "limit"],
        |ui| {
            value_column(ui, |ui| {
                let edit = SizeField::new(id, "Disk per run", cap)
                    .may_be_empty(None, "No cap")
                    .range(MIB, u64::from(u32::MAX) * MIB)
                    .granule(MIB)
                    .figure()
                    .show(ui, NUMERIC_FIELD_WIDTH.min(control_width(ui)))
                    .edit;
                let mib = match edit {
                    Some(SizeEdit::Set(bytes)) => bytes / MIB,
                    Some(SizeEdit::Cleared) => 0,
                    None => return,
                };
                state
                    .model
                    .preferences
                    .set_scalar(
                        ScalarPreference::DiskPerRunMib,
                        u32::try_from(mib).expect("the field takes no more MiB than a u32 holds"),
                    )
                    .expect("the field holds the size inside the preference domain");
            });
        },
    );
}

/// The free space a run leaves on the drive its results go to: a run that
/// reaches it pauses until there is room again.
fn disk_reserve_row(ui: &mut Ui, state: &mut PreferencesDialogs<'_>) {
    let id = egui::Id::new("preferences.simulation.disk-reserve");
    let reserve = state.model.preferences.disk_reserve_bytes();
    let refusal = SizeField::refusal(ui.ctx(), id, Some(reserve));
    refusable_row(
        ui,
        "Disk reserve",
        "The free space a run leaves on the drive its results go to. A run that reaches it \
         pauses until you free some space.",
        refusal.as_deref(),
        &["storage", "space", "free", "drive", "pause"],
        |ui| {
            value_column(ui, |ui| {
                let edit = SizeField::new(id, "Disk reserve", Some(reserve))
                    .range(0, u64::from(u32::MAX) * MIB)
                    .granule(MIB)
                    .figure()
                    .show(ui, NUMERIC_FIELD_WIDTH.min(control_width(ui)))
                    .edit;
                if let Some(SizeEdit::Set(bytes)) = edit {
                    state
                        .model
                        .preferences
                        .set_scalar(
                            ScalarPreference::DiskReserveMib,
                            u32::try_from(bytes / MIB)
                                .expect("the field takes no more MiB than a u32 holds"),
                        )
                        .expect("the field holds the size inside the preference domain");
                }
            });
        },
    );
}
