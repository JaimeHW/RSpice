//! The settings each Preferences page holds.
//!
//! Every row here reaches a preference the running application reads. A row
//! whose value nothing consumes is a control that does nothing, which is worse
//! than an absent one: it tells a reader the behaviour is configurable and
//! then does not configure it. Where this file is thinner than the preference
//! store is wide, that is why — the store keeps keys for domains that have no
//! runtime owner yet, and they stay off the page until one exists.

#[cfg(not(target_arch = "wasm32"))]
pub mod libraries;
mod navigation;
pub mod paths;
pub mod simulation;
mod startup_files;
mod waveform_defaults;

use egui::Ui;

use crate::ui::tokens::Tokens;
use crate::ui::widgets::select;
use crate::ui::{Density, EngineeringCanvasTheme, Mode};
use crate::workbench::{
    BackgroundTaskAttention, ChoicePreference, ConsoleLaunchBehavior, FolderListPreference,
    ScalarPreference, TogglePreference, WorkspacePreferences, WorkspacePreset,
};

use super::preferences_shell::{
    PreferenceCategory, action_buttons, control_width, preference_row, preference_switch,
    searchable_row, section_heading, segmented, value_column,
};
use super::{PreferencePageActions, PreferencesDialogs};

/// Width of a numeric field, which is sized to the figures it holds rather
/// than to the control column the selects share: a size's number with its
/// unit menu after it, so a size stands as wide as the figures above and
/// below it.
const NUMERIC_FIELD_WIDTH: f32 = 124.0;

/// What the autosave timer writes.
#[cfg(not(target_arch = "wasm32"))]
const AUTOSAVE_HELP: &str = "Keeps a recovery copy of the open project's unsaved changes.";
#[cfg(target_arch = "wasm32")]
const AUTOSAVE_HELP: &str = "Saves the working session in this browser.";

pub fn render(
    ui: &mut Ui,
    category: PreferenceCategory,
    state: &mut PreferencesDialogs<'_>,
    actions: &mut PreferencePageActions,
) {
    match category {
        PreferenceCategory::Appearance => appearance(ui, state),
        PreferenceCategory::Accessibility => accessibility(ui, state),
        PreferenceCategory::Workspace => workspace(ui, state),
        PreferenceCategory::Navigation => navigation::page(ui, state),
        PreferenceCategory::Shortcuts => {
            super::shortcut_preferences::render_page(ui, state, actions);
        }
        PreferenceCategory::Units => units(ui, state),
        PreferenceCategory::Simulation => simulation::page(ui, state),
        PreferenceCategory::Schematic => schematic(ui, state),
        PreferenceCategory::Projects => projects(ui, state, actions),
        PreferenceCategory::Paths => paths::page(ui, state, actions),
        PreferenceCategory::Results => results(ui, state),
    }
}

fn toggle_row(
    ui: &mut Ui,
    state: &mut PreferencesDialogs<'_>,
    key: TogglePreference,
    title: &'static str,
    detail: &'static str,
    accessible_label: &'static str,
) {
    preference_row(ui, title, detail, |ui| {
        value_column(ui, |ui| {
            let mut value = state.model.preferences.toggle(key);
            if preference_switch(ui, key.stable_id(), accessible_label, &mut value) {
                state.model.preferences.set_toggle(key, value);
            }
        });
    });
}

fn scalar_row(
    ui: &mut Ui,
    state: &mut PreferencesDialogs<'_>,
    key: ScalarPreference,
    title: &'static str,
    detail: &'static str,
    range: std::ops::RangeInclusive<u32>,
) {
    preference_row(ui, title, detail, |ui| {
        value_column(ui, |ui| {
            let mut value = state.model.preferences.scalar(key);
            // A field holding at most two digits, at the width two digits
            // need. Stretched to the column a select uses, it reads as an
            // empty text box with a stray number floating in the middle.
            let response = ui.add_sized(
                [
                    NUMERIC_FIELD_WIDTH.min(control_width(ui)),
                    Tokens::get(ui.ctx()).metrics.ctl_h,
                ],
                egui::DragValue::new(&mut value).range(range).speed(1.0),
            );
            response.widget_info(|| {
                egui::WidgetInfo::labeled(egui::WidgetType::DragValue, true, title)
            });
            if response.changed() {
                state
                    .model
                    .preferences
                    .set_scalar(key, value)
                    .expect("numeric control constrains the complete preference domain");
            }
        });
    });
}

/// The ceiling on concurrent solver workers for one run.
///
/// Its own row rather than a `scalar_row` for two reasons: the help line has
/// to state how many cores this machine actually has, and zero is not a
/// quantity here but the word "All", so the field prints it rather than the
/// digit. The engine narrows whatever is asked for to the parallelism the
/// host reports, which is why a value above the detected count is accepted
/// instead of refused — a session carried to a smaller machine stays valid.
fn solver_threads_row(ui: &mut Ui, state: &mut PreferencesDialogs<'_>) {
    let detected = std::thread::available_parallelism().map_or(1, std::num::NonZeroUsize::get);
    let help = format!(
        "Concurrent workers for one run. {detected} logical core{} on this machine.",
        if detected == 1 { "" } else { "s" }
    );
    searchable_row(ui, "Solver threads", &help, &["cpu", "workers"], |ui| {
        value_column(ui, |ui| {
            let mut value = state
                .model
                .preferences
                .scalar(ScalarPreference::LocalParallelSlots);
            let response = ui.add_sized(
                [
                    NUMERIC_FIELD_WIDTH.min(control_width(ui)),
                    Tokens::get(ui.ctx()).metrics.ctl_h,
                ],
                egui::DragValue::new(&mut value)
                    .range(0..=u32::try_from(detected).unwrap_or(u32::MAX))
                    .speed(1.0)
                    .custom_formatter(|value, _| {
                        if value < 1.0 {
                            "All".to_owned()
                        } else {
                            format!("{value:.0}")
                        }
                    }),
            );
            response.widget_info(|| {
                egui::WidgetInfo::labeled(egui::WidgetType::DragValue, true, "Solver threads")
            });
            if response.changed() {
                state
                    .model
                    .preferences
                    .set_scalar(ScalarPreference::LocalParallelSlots, value)
                    .expect("the detected core count is inside the preference domain");
            }
        });
    });
}

fn choice_row(
    ui: &mut Ui,
    state: &mut PreferencesDialogs<'_>,
    key: ChoicePreference,
    title: &'static str,
    detail: &'static str,
    options: &'static [&'static str],
) {
    keyword_choice_row(ui, state, key, title, detail, options, &[]);
}

/// A [`choice_row`] a search also finds by `keywords`, the words people type
/// for the setting. Its option labels are searched either way.
fn keyword_choice_row(
    ui: &mut Ui,
    state: &mut PreferencesDialogs<'_>,
    key: ChoicePreference,
    title: &'static str,
    detail: &'static str,
    options: &'static [&'static str],
    keywords: &[&str],
) {
    let terms = options.iter().chain(keywords).copied().collect::<Vec<_>>();
    searchable_row(ui, title, detail, &terms, |ui| {
        value_column(ui, |ui| {
            let active = state.model.preferences.choice(key);
            let labels = options
                .iter()
                .map(|label| (*label).to_owned())
                .collect::<Vec<_>>();
            let id = format!("preferences.choice.{key:?}");
            if let Some(selected) =
                select(ui, &id, title, options[active], &labels, control_width(ui))
            {
                state
                    .model
                    .preferences
                    .set_choice(key, selected)
                    .expect("page descriptors constrain every preference choice");
            }
        });
    });
}

fn appearance(ui: &mut Ui, state: &mut PreferencesDialogs<'_>) {
    searchable_row(
        ui,
        "Color mode",
        "A Windows contrast theme takes precedence over this.",
        &[
            "Dark",
            "Light",
            "System",
            "High contrast",
            "theme",
            "night",
            "appearance",
            "accessibility",
        ],
        |ui| {
            value_column(ui, |ui| {
                let active = Mode::ALL
                    .iter()
                    .position(|mode| *mode == state.workbench.theme.mode)
                    .unwrap_or_default();
                let labels = Mode::ALL.map(|mode| mode.label().to_owned());
                if let Some(selected) = select(
                    ui,
                    "preferences.appearance.color-mode",
                    "Color mode",
                    &labels[active],
                    &labels,
                    control_width(ui),
                ) {
                    state.workbench.theme.mode = Mode::ALL[selected];
                }
            });
        },
    );
    const DENSITIES: [&str; 2] = ["Compact", "Comfortable"];
    searchable_row(
        ui,
        "Density",
        "Control and row height with a mouse. Touch screens use the touch-target size.",
        &["Compact", "Comfortable", "spacing", "padding"],
        |ui| {
            value_column(ui, |ui| {
                let mut selected = usize::from(state.workbench.theme.density == Density::Relaxed);
                if segmented(
                    ui,
                    "preferences.appearance.density",
                    &DENSITIES,
                    &mut selected,
                ) {
                    state.workbench.theme.density = if selected == 0 {
                        Density::Compact
                    } else {
                        Density::Relaxed
                    };
                }
            });
        },
    );
    // The zoom factor the shell applies on every frame. It has been a stored
    // preference with no control since the dialog was written, so the only way
    // to change it was to edit the session file.
    keyword_choice_row(
        ui,
        state,
        ChoicePreference::InterfaceScale,
        "Interface scale",
        "Zoom for every panel and dialog.",
        &["100%", "110%", "125%", "150%", "175%", "200%"],
        &["size", "font", "text", "dpi", "magnify"],
    );
    keyword_choice_row(
        ui,
        state,
        ChoicePreference::EditorFontSize,
        "Editor font size",
        "Text in the source editors. Ctrl+= and Ctrl+- change it from the keyboard.",
        &[
            "9 pt", "10 pt", "11 pt", "12 pt", "13 pt", "14 pt", "16 pt", "18 pt", "20 pt",
        ],
        &["zoom", "text", "code", "magnify"],
    );
    // Which installed CJK face letters a Han character. A browser letters
    // none until it fetches them, so the row is the desktop's.
    #[cfg(not(target_arch = "wasm32"))]
    keyword_choice_row(
        ui,
        state,
        ChoicePreference::HanForm,
        "Han characters",
        "The regional form where a sheet's language does not set one.",
        &[
            "Automatic",
            "Simplified Chinese",
            "Traditional Chinese",
            "Hong Kong",
            "Japanese",
            "Korean",
        ],
        &[
            "CJK", "hanzi", "kanji", "hanja", "glyph", "font", "language",
        ],
    );
    searchable_row(
        ui,
        "Engineering canvas theme",
        "Background and ink for schematic, layout and waveform canvases.",
        &["colors", "palette", "background"],
        |ui| {
            let themes = EngineeringCanvasTheme::ALL;
            let labels = themes
                .iter()
                .map(|theme| theme.label().to_owned())
                .collect::<Vec<_>>();
            let active = themes
                .iter()
                .position(|theme| *theme == state.workbench.theme.canvas_theme)
                .unwrap_or_default();
            value_column(ui, |ui| {
                if let Some(selected) = select(
                    ui,
                    "preferences.appearance.canvas-theme",
                    "Engineering canvas theme",
                    &labels[active],
                    &labels,
                    control_width(ui),
                ) {
                    state.workbench.theme.canvas_theme = themes[selected];
                }
            });
        },
    );
    searchable_row(
        ui,
        "Canvas contrast",
        "How strongly the grid and symbol ink stand out from the canvas.",
        &["brightness", "grid"],
        |ui| {
            value_column(ui, |ui| {
                // A slider sizes itself from `spacing.slider_width` and
                // ignores the size `add_sized` asks for, so it has to be told
                // the control column's width rather than given it. Told that,
                // its track ends where the selects above and below it end.
                let width = control_width(ui);
                ui.spacing_mut().slider_width = width;
                let response = ui.add_sized(
                    [width, Tokens::get(ui.ctx()).metrics.ctl_h],
                    egui::Slider::new(&mut state.workbench.theme.canvas_contrast, 0..=100)
                        .show_value(false),
                );
                response.widget_info(|| {
                    egui::WidgetInfo::labeled(egui::WidgetType::Slider, true, "Canvas contrast")
                });
            });
        },
    );
    preference_row(
        ui,
        "Color-safe traces",
        "Distinguish traces by line style and marker as well as color.",
        |ui| {
            value_column(ui, |ui| {
                preference_switch(
                    ui,
                    "result-document.settingspagecontent.enable-color-safe-traces.425c2b40",
                    "Enable color-safe traces",
                    &mut state.workbench.theme.colorblind_traces,
                );
            });
        },
    );
}

fn workspace(ui: &mut Ui, state: &mut PreferencesDialogs<'_>) {
    // An "Engineering profile" row used to open this page. It narrowed one
    // specialist tool list and nothing else, so it told a reader the
    // workbench was tailored to their domain when it was not.
    section_heading(ui, "Layout");
    preference_row(
        ui,
        "Workspace preset",
        "Which panes a workspace opens with.",
        |ui| {
            value_column(ui, |ui| {
                let mut selected = state.model.preferences.workspace().preset().index();
                if segmented(
                    ui,
                    "preferences.workspace.preset",
                    &["Engineering", "Canvas", "Diagnostics"],
                    &mut selected,
                ) {
                    let preset = WorkspacePreset::from_index(selected)
                        .expect("workspace preset segments define the complete domain");
                    state.model.preferences.workspace_mut().set_preset(preset);
                    state.workbench.set_workspace_preset(preset);
                    state.workbench.apply_workspace_preset(preset);
                }
            });
        },
    );
    preference_row(
        ui,
        "Console on launch",
        "Problems navigation and run blockers always open it.",
        |ui| {
            value_column(ui, |ui| {
                let mut selected = state
                    .model
                    .preferences
                    .workspace()
                    .console_on_launch()
                    .index();
                if segmented(
                    ui,
                    "preferences.workspace.console-on-launch",
                    &["Collapsed", "Open"],
                    &mut selected,
                ) {
                    let behavior = ConsoleLaunchBehavior::from_index(selected)
                        .expect("console launch segments define the complete domain");
                    state
                        .model
                        .preferences
                        .workspace_mut()
                        .set_console_on_launch(behavior);
                    state
                        .workbench
                        .apply_console_launch_behavior(behavior.is_open());
                }
            });
        },
    );
    // A "Dock sizes" row used to sit here reading back the navigator,
    // inspector and console widths in pixels, and after it a "Manage
    // layouts…" button for a dialog that applies the same three templates as
    // the preset row above. The dialog stays on the Window menu.

    // Solver threads used to open this section; it is on the Simulation page.
    section_heading(ui, "Background work");
    preference_row(
        ui,
        "Task attention",
        "How finished background runs are announced. A run never takes focus.",
        |ui| {
            value_column(ui, |ui| {
                let options = [
                    "Notify on completion and failure",
                    "Notify on failure only",
                    "Silent",
                ];
                let option_labels = options.map(str::to_owned);
                let active = state
                    .model
                    .preferences
                    .workspace()
                    .background_task_attention()
                    .index();
                if let Some(selected) = select(
                    ui,
                    "preferences.workspace.background-task-attention",
                    "Task attention",
                    options[active],
                    &option_labels,
                    control_width(ui),
                ) {
                    state
                        .model
                        .preferences
                        .workspace_mut()
                        .set_background_task_attention(
                            BackgroundTaskAttention::from_index(selected)
                                .expect("background-attention options define the complete domain"),
                        );
                }
            });
        },
    );
    background_alerts(ui);
}

/// The browser's own notification for a run that ends while its tab is out
/// of sight: a tab has no taskbar to mark. The site may raise one only with
/// the browser's permission, asked for from the press that turns it on.
/// Task attention above still decides which outcomes are worth it.
fn background_alerts(ui: &mut Ui) {
    use crate::workbench::browser::background_alerts::{
        self as alerts, AWAY_AFTER_SECONDS, BackgroundAlerts,
    };

    let state = alerts::background_alerts();
    if state == BackgroundAlerts::Unavailable {
        return;
    }
    let help = match state {
        BackgroundAlerts::Blocked => "The browser refuses notifications from this site. Allow \
                                      them in its site settings, then turn this on."
            .to_owned(),
        BackgroundAlerts::Asking => "Waiting for the browser's permission.".to_owned(),
        _ => format!(
            "When this tab is hidden, a run that took {AWAY_AFTER_SECONDS} s or more raises a \
             browser notification."
        ),
    };
    preference_row(ui, "Browser notifications", &help, |ui| {
        value_column(ui, |ui| {
            ui.add_enabled_ui(state != BackgroundAlerts::Blocked, |ui| {
                let mut value = state.is_chosen();
                if preference_switch(
                    ui,
                    "preferences.workspace.background-alerts",
                    "Notify outside this tab when a run ends",
                    &mut value,
                ) {
                    alerts::set_background_alerts(ui.ctx(), value);
                }
            });
        });
    });
}

fn units(ui: &mut Ui, state: &mut PreferencesDialogs<'_>) {
    choice_row(
        ui,
        state,
        ChoicePreference::EngineeringSuffixes,
        "Engineering suffixes",
        "How values typed into property and analysis fields are read. Netlists always follow SPICE.",
        &[
            "10M is mega, 10m is milli",
            "As SPICE · 10M and 10m are both milli",
        ],
    );
    choice_row(
        ui,
        state,
        ChoicePreference::FrequencyDisplay,
        "Frequency display",
        "Frequency axes and readouts. Values are stored in hertz.",
        &["Hz · engineering prefixes", "rad/s"],
    );
    choice_row(
        ui,
        state,
        ChoicePreference::TemperatureDisplay,
        "Temperature display",
        "Temperatures in forms, readouts and the toolbar. Values are stored in kelvin.",
        &["°C", "K", "°F"],
    );
    choice_row(
        ui,
        state,
        ChoicePreference::CopiedValueFormat,
        "Copied values",
        "Format of values copied from readouts and tables. Copies keep full precision.",
        &[
            "Engineering notation + unit",
            "Scientific notation + SI unit",
        ],
    );
    // A "Locale, date, time and numeric format" row used to sit here whose
    // whole value column was the static sentence "System locale · portable
    // engineering files". There is no locale setting behind it.
    section_heading(ui, "Angles and input");
    choice_row(
        ui,
        state,
        ChoicePreference::AngleDisplay,
        "Angle display",
        "Phase and angle axes and readouts.",
        &["Degrees", "Radians"],
    );
    choice_row(
        ui,
        state,
        ChoicePreference::TimeFrequencyInput,
        "Time and frequency input",
        "Infer: a bare number or SPICE suffix takes the field's unit (49n is 49 ns). Always: the unit is typed (5ns, 2GHz).",
        &["Always require a unit", "Infer from field quantity"],
    );
    choice_row(
        ui,
        state,
        ChoicePreference::DecimalSeparatorInput,
        "Decimal separator on input",
        "Files and netlists always use a period.",
        &["Follow system locale", "Period only"],
    );
}

fn schematic(ui: &mut Ui, state: &mut PreferencesDialogs<'_>) {
    // Junction dots and wire routing are one bit each of one stored choice,
    // so the values an earlier build wrote keep their meaning.
    use crate::workbench::app_state::schematic_preferences::{
        ANY_ANGLE_ROUTING, MANUAL_JUNCTION_DOTS, NET_NAME_CHARACTERS,
    };
    fn junction_bit_row(
        ui: &mut Ui,
        state: &mut PreferencesDialogs<'_>,
        bit: usize,
        (title, help, id): (&'static str, &'static str, &'static str),
        options: [&'static str; 2],
    ) {
        preference_row(ui, title, help, |ui| {
            value_column(ui, |ui| {
                let stored = state
                    .model
                    .preferences
                    .choice(ChoicePreference::WireJunctionBehavior);
                let mut selected = usize::from(stored & bit != 0);
                if segmented(ui, id, &options, &mut selected) {
                    state
                        .model
                        .preferences
                        .set_choice(
                            ChoicePreference::WireJunctionBehavior,
                            (stored & !bit) | if selected == 1 { bit } else { 0 },
                        )
                        .expect("junction and routing bits stay inside the domain");
                }
            });
        });
    }

    preference_row(
        ui,
        "Cursor",
        "A full-screen crosshair follows the mouse over the canvas.",
        |ui| {
            value_column(ui, |ui| {
                let mut selected = state
                    .model
                    .preferences
                    .choice(ChoicePreference::SchematicCursor);
                if segmented(
                    ui,
                    "preferences.schematic.cursor",
                    &["Tool cursors", "Full-screen crosshair"],
                    &mut selected,
                ) {
                    state
                        .model
                        .preferences
                        .set_choice(ChoicePreference::SchematicCursor, selected)
                        .expect("schematic-cursor segments define the complete domain");
                }
            });
        },
    );
    // Operating-point annotation is set where it works, in View > Visibility.
    toggle_row(
        ui,
        state,
        TogglePreference::CrossProbeBehavior,
        "Cross-probe behavior",
        "Selecting a net or device highlights its netlist line and trace.",
        "Enable cross-probe behavior",
    );
    toggle_row(
        ui,
        state,
        TogglePreference::IncrementalConnectivityChecks,
        "Live checking",
        "Check open pins, floating nets, wiring and names as each edit settles.",
        "Enable live checking",
    );
    section_heading(ui, "Editing and hierarchy");
    junction_bit_row(
        ui,
        state,
        MANUAL_JUNCTION_DOTS,
        (
            "Junction dots",
            "Automatic adds a dot where a wire tees into another. Applies to open schematics.",
            "preferences.schematic.junction-dots",
        ),
        ["Automatic", "Manual"],
    );
    choice_row(
        ui,
        state,
        ChoicePreference::SelectionCrossingPolicy,
        "Drag selection",
        "By direction: left-to-right encloses, right-to-left touches. Or always enclose, or touch.",
        &[
            "By drag direction",
            "Enclosed objects only",
            "Touched objects",
        ],
    );
    toggle_row(
        ui,
        state,
        TogglePreference::HierarchicalEditInPlace,
        "Edit-in-place hierarchy",
        "Descending opens the child in its occurrence; off opens the master on its own.",
        "Enable hierarchical edit in place",
    );
    // A schematic keeps its own grid, routing and net-name characters, so
    // these seed new ones; the open schematic's are set where it is edited.
    section_heading(ui, "New schematics");
    preference_row(
        ui,
        "Grid and snap",
        "For schematics created from now on. The Inspector sets the open one's.",
        |ui| {
            value_column(ui, |ui| {
                let mut selected = state
                    .model
                    .preferences
                    .choice(ChoicePreference::SchematicGrid);
                // New schematics take the project's default drawing sheet.
                let unit = state
                    .model
                    .workspace
                    .content
                    .design_management
                    .drawing_sheet_settings()
                    .default_format
                    .display_unit;
                let labels = crate::state::SchematicGridPitch::ALL
                    .map(|pitch| crate::state::policy_labels::grid_pitch_label(pitch, unit));
                if segmented(
                    ui,
                    "preferences.schematic.grid",
                    &labels.each_ref().map(String::as_str),
                    &mut selected,
                ) {
                    state
                        .model
                        .preferences
                        .set_choice(ChoicePreference::SchematicGrid, selected)
                        .expect("schematic-grid segments define the complete domain");
                }
            });
        },
    );
    junction_bit_row(
        ui,
        state,
        ANY_ANGLE_ROUTING,
        (
            "Wire routing",
            "For schematics created from now on. The View menu sets the open one's.",
            "preferences.schematic.wire-routing",
        ),
        ["Orthogonal", "Any angle"],
    );
    const NET_NAME_LABELS: [&str; 2] = [NET_NAME_CHARACTERS[0].1, NET_NAME_CHARACTERS[1].1];
    choice_row(
        ui,
        state,
        ChoicePreference::NetNamingPolicy,
        "Net name characters",
        "For schematics created from now on. Names ignore case: Out and out are one net.",
        &NET_NAME_LABELS,
    );
}

fn results(ui: &mut Ui, state: &mut PreferencesDialogs<'_>) {
    scalar_row(
        ui,
        state,
        ScalarPreference::DisplayedSignificantDigits,
        "Displayed significant digits",
        "Digits in readouts and tables. Copied values keep full precision.",
        3..=17,
    );
    choice_row(
        ui,
        state,
        ChoicePreference::CursorInterpolation,
        "Cursor interpolation",
        "How cursor readouts estimate values between simulated points.",
        &[
            "Monotone cubic where valid",
            "Linear",
            "Nearest accepted point",
        ],
    );
    keyword_choice_row(
        ui,
        state,
        ChoicePreference::ComplexNumberDisplay,
        "Complex-number display",
        "Phase uses the angle unit set in Units and notation.",
        &["Magnitude and phase", "Real and imaginary"],
        &["polar", "cartesian", "bode"],
    );
    // A "Large-dataset display" row used to follow, offering to sample long
    // runs uniformly (which drops peaks) or not at all (which stalls). Every
    // pane now keeps each pixel column's extremes. The export format that
    // used to sit after it is asked by "Export dataset…" itself.
    waveform_defaults::section(ui, state);
}

/// The settings file, what saving a project does, and where a deck's
/// libraries are looked for. The solver preset a new project starts from is
/// on the Simulation page, with the other settings a new plan takes.
fn projects(ui: &mut Ui, state: &mut PreferencesDialogs<'_>, actions: &mut PreferencePageActions) {
    // One file holding every preference and the shortcut library in use.
    preference_row(
        ui,
        "Settings file",
        "Move your preferences and shortcuts to another machine.",
        |ui| {
            let buttons = [
                (
                    "preferences.projects.settings-import",
                    "Import\u{2026}",
                    None,
                ),
                (
                    "preferences.projects.settings-export",
                    "Export\u{2026}",
                    None,
                ),
                // A browser keeps the file in its own storage, which no file
                // manager can open.
                #[cfg(not(target_arch = "wasm32"))]
                (
                    "preferences.projects.settings-show",
                    "Show file",
                    state
                        .preferences_file
                        .folder()
                        .is_none()
                        .then_some("Preferences are not kept in a file on this machine."),
                ),
            ];
            match action_buttons(ui, &buttons) {
                Some(0) => actions.import_settings_file = true,
                Some(1) => actions.export_settings_file = true,
                Some(_) => actions.show_settings_file = true,
                None => {}
            }
        },
    );
    preference_row(ui, "Autosave interval", AUTOSAVE_HELP, |ui| {
        let values = [5_u8, 2, 10];
        let labels = ["5 minutes", "2 minutes", "10 minutes"]
            .map(str::to_owned)
            .to_vec();
        let active = values
            .iter()
            .position(|minutes| *minutes == state.platform.autosave_minutes)
            .unwrap_or_default();
        value_column(ui, |ui| {
            if let Some(selected) = select(
                ui,
                "preferences.projects.autosave",
                "Autosave interval",
                &labels[active],
                &labels,
                control_width(ui),
            ) {
                state.platform.autosave_minutes = values[selected];
            }
        });
    });
    toggle_row(
        ui,
        state,
        TogglePreference::RunDesignChecksOnSave,
        "Design checks on save",
        "Findings are reported after the save completes. A save is never refused by them.",
        "Run design checks on save",
    );
    startup_files::section(ui, state);
    #[cfg(not(target_arch = "wasm32"))]
    libraries::section(ui, state);
}

fn accessibility(ui: &mut Ui, state: &mut PreferencesDialogs<'_>) {
    preference_row(
        ui,
        "Reduced motion",
        "Disables non-essential transitions and animated progress.",
        |ui| {
            value_column(ui, |ui| {
                let mut value = state
                    .model
                    .preferences
                    .toggle(TogglePreference::ReducedMotion);
                if preference_switch(
                    ui,
                    "preferences.accessibility.reduced-motion",
                    "Reduce interface motion",
                    &mut value,
                ) {
                    state
                        .model
                        .preferences
                        .set_toggle(TogglePreference::ReducedMotion, value);
                }
            });
        },
    );
    preference_row(
        ui,
        "Canvas keyboard navigation",
        "Move between parts, wires, labels and probes on the schematic with the arrow keys.",
        |ui| {
            value_column(ui, |ui| {
                let mut value = state
                    .model
                    .preferences
                    .toggle(TogglePreference::CanvasKeyboardNavigation);
                if preference_switch(
                    ui,
                    "preferences.accessibility.canvas-keyboard-navigation",
                    "Enable canvas keyboard navigation",
                    &mut value,
                ) {
                    state
                        .model
                        .preferences
                        .set_toggle(TogglePreference::CanvasKeyboardNavigation, value);
                }
            });
        },
    );
    #[cfg(target_arch = "wasm32")]
    preference_row(
        ui,
        "Speak control changes (browser)",
        "Uses the browser speech fallback while a semantic accessibility tree is unavailable.",
        |ui| {
            value_column(ui, |ui| {
                let mut value = *state.browser_spoken_feedback;
                if preference_switch(
                    ui,
                    "preferences.accessibility.browser-spoken-feedback",
                    "Speak control changes (browser)",
                    &mut value,
                ) {
                    set_browser_spoken_feedback(state, value);
                }
            });
        },
    );
}

/// Store the browser speech opt-in and hand it to the browser in the same
/// step, so the row and Restore defaults cannot disagree about either.
fn set_browser_spoken_feedback(state: &mut PreferencesDialogs<'_>, enabled: bool) {
    *state.browser_spoken_feedback = enabled;
    #[cfg(target_arch = "wasm32")]
    crate::workbench::browser::accessibility::set_spoken_feedback(enabled);
}

/// Put every setting on `category`'s page back to what RSpice ships.
///
/// Page-scoped rather than global: a reader who has made one page unreadable
/// wants that page back, not a dialog that also discards their unit system and
/// their key bindings. The lists below are the settings each page shows, so a
/// row added to a page without being added here is a row the footer's control
/// silently skips — which the test at the bottom of this file checks for.
///
/// Shortcuts are the one page this does not write directly: their shipped
/// profile is handed to `actions` and saved before it goes live, the same
/// way an edit made on the page is.
pub fn restore_defaults(
    category: PreferenceCategory,
    state: &mut PreferencesDialogs<'_>,
    actions: &mut PreferencePageActions,
) {
    let preferences = &mut state.model.preferences;
    match category {
        PreferenceCategory::Appearance => {
            state.workbench.theme = crate::ui::Theme::default();
            preferences.restore_defaults(
                &[
                    ChoicePreference::InterfaceScale,
                    ChoicePreference::EditorFontSize,
                    ChoicePreference::HanForm,
                ],
                &[],
                &[],
            );
        }
        PreferenceCategory::Accessibility => {
            preferences.restore_defaults(
                &[],
                &[
                    TogglePreference::ReducedMotion,
                    TogglePreference::CanvasKeyboardNavigation,
                ],
                &[],
            );
            // Applied the way the row applies it, so the browser stops
            // speaking on the same frame the switch turns off.
            set_browser_spoken_feedback(state, false);
        }
        PreferenceCategory::Workspace => {
            let workspace = preferences.workspace_mut();
            *workspace = WorkspacePreferences::default();
            let preset = workspace.preset();
            let console = workspace.console_on_launch();
            state.workbench.set_workspace_preset(preset);
            state.workbench.apply_workspace_preset(preset);
            state
                .workbench
                .apply_console_launch_behavior(console.is_open());
        }
        PreferenceCategory::Navigation => preferences.restore_defaults(
            &[
                ChoicePreference::CanvasWheel,
                ChoicePreference::CanvasZoomSpeed,
                ChoicePreference::CanvasPanButton,
            ],
            &[
                TogglePreference::InvertWheelZoom,
                TogglePreference::CanvasEdgePan,
            ],
            &[],
        ),
        PreferenceCategory::Shortcuts => {
            // The bindings and the binding policies are one profile, and
            // replacing it has to go through the persist-before-live owner
            // that the editor and the policy rows already use.
            let mut shipped = preferences.shortcuts().clone();
            shipped.restore_shipped();
            actions.shortcut_policy_candidate = Some(shipped);
        }
        PreferenceCategory::Units => preferences.restore_defaults(
            &[
                ChoicePreference::EngineeringSuffixes,
                ChoicePreference::FrequencyDisplay,
                ChoicePreference::TemperatureDisplay,
                ChoicePreference::CopiedValueFormat,
                ChoicePreference::AngleDisplay,
                ChoicePreference::TimeFrequencyInput,
                ChoicePreference::DecimalSeparatorInput,
            ],
            &[],
            &[],
        ),
        PreferenceCategory::Schematic => preferences.restore_defaults(
            &[
                ChoicePreference::SchematicGrid,
                ChoicePreference::SchematicCursor,
                ChoicePreference::WireJunctionBehavior,
                ChoicePreference::SelectionCrossingPolicy,
                ChoicePreference::NetNamingPolicy,
            ],
            &[
                TogglePreference::CrossProbeBehavior,
                TogglePreference::IncrementalConnectivityChecks,
                TogglePreference::HierarchicalEditInPlace,
            ],
            &[],
        ),
        PreferenceCategory::Simulation => {
            preferences.restore_defaults(
                &[ChoicePreference::DefaultSolverPreset],
                &[],
                &[
                    ScalarPreference::LocalParallelSlots,
                    ScalarPreference::SimultaneousTasks,
                    ScalarPreference::RunsKept,
                    ScalarPreference::DiskPerRunMib,
                    ScalarPreference::DiskReserveMib,
                ],
            );
            preferences.restore_folder_defaults(&[FolderListPreference::ResultsFolder]);
        }
        PreferenceCategory::Projects => {
            state.platform.autosave_minutes = crate::services::session::DEFAULT_AUTOSAVE_MINUTES;
            preferences.restore_defaults(
                &[ChoicePreference::StartupProject],
                &[
                    TogglePreference::RunDesignChecksOnSave,
                    TogglePreference::KeepSaveBackup,
                ],
                &[
                    ScalarPreference::RecentFilesListed,
                    ScalarPreference::CheckpointBudgetMib,
                ],
            );
            let had_library_folders = !preferences
                .folders(FolderListPreference::LibraryFolders)
                .is_empty();
            preferences.restore_folder_defaults(&[FolderListPreference::LibraryFolders]);
            if had_library_folders {
                state.model.invalidate_source_evidence();
            }
            state.trim_recent_files();
        }
        PreferenceCategory::Paths => paths::restore_defaults(state, actions),
        PreferenceCategory::Results => {
            preferences.restore_defaults(
                &[
                    ChoicePreference::CursorInterpolation,
                    ChoicePreference::ComplexNumberDisplay,
                    ChoicePreference::WaveTraceWidth,
                    ChoicePreference::AcMagnitude,
                    ChoicePreference::AcFrequencyAxis,
                    ChoicePreference::AcPhase,
                ],
                &[TogglePreference::WaveMinorGrid],
                &[ScalarPreference::DisplayedSignificantDigits],
            );
            waveform_defaults::apply_to_viewer(state);
        }
    }
}
