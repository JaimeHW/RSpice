//! The DC operating-point form: the temperature the point is solved at, the
//! startup policy that reaches it, and what the solved point reports.
//!
//! Two of its rows exclude each other. An initial guess and a node
//! initialization that cannot both be honoured is not a configuration the
//! engine has, so each row greys the combinations the other rules out rather
//! than letting the pair be set and then refused at preflight.

use egui::Ui;

use crate::quantity::StatedUnit;
use crate::simulation::dialog::OpDialogState;

use super::{
    OpContextAvailability, QuantityPresentationPolicy, UiNumberLocale, choice_row,
    choice_row_with_disabled, field_cell, hinted_quantity_input_row, mono_input,
};
use crate::ui::widgets::{SegmentedWidth, segmented};
use crate::workbench::surfaces::simulate::drafts;

pub(super) const OP_FIELD_LABELS: [&str; 8] = [
    "Temperature",
    "Initial guess",
    "Node initialization",
    "Homotopy strategy",
    "Annotate schematic",
    "Device detail",
    "Save device OP",
    "Accuracy preset",
];

/// Where the point's temperature comes from: each point's own, from the
/// temperature row on Corners & sweeps (27 °C when there is none), the
/// nominal 27 °C whatever that row says, or the value the next field states.
pub(super) const OP_TEMPERATURE_CHOICES: [&str; 3] = ["Per point", "Nominal 27 \u{00b0}C", "Fixed"];

/// The caption over the value the "Fixed" choice states.
const OP_FIXED_TEMPERATURE: &str = "Fixed temperature";

pub(super) const OP_INITIAL_GUESS_CHOICES: [&str; 5] = [
    "Automatic",
    "Previous converged solution",
    "User node voltages",
    "Zero state",
    "Previous solution, compatible circuit",
];

pub(super) const OP_NODE_INITIALIZATION_CHOICES: [&str; 4] = [
    "Use IC / nodeset",
    "Ignore IC and nodeset",
    "Force .ic values",
    "Validate initialization only",
];

pub(super) const OP_HOMOTOPY_CHOICES: [&str; 5] = [
    "Adaptive",
    "Source stepping",
    "Gmin stepping",
    "Pseudo-transient",
    "None",
];

pub(super) const OP_ANNOTATION_CHOICES: [&str; 4] = [
    "Voltages + currents",
    "Voltages only",
    "Voltages + device OP",
    "None",
];

pub(super) const OP_DEVICE_DETAIL_CHOICES: [&str; 4] = [
    "Selected + violations",
    "All devices",
    "Violations only",
    "None",
];

pub(super) const OP_SAVE_DEVICE_CHOICES: [&str; 3] = ["Enabled", "Disabled", "Final point only"];

pub(super) const OP_ACCURACY_CHOICES: [&str; 4] = ["Fast", "Balanced", "Accurate", "Robust"];

pub(super) const OP_STARTUP_CONFLICT: &str =
    "This initial-guess and node-initialization combination is not executable";

pub(super) fn op_initial_guess_disabled(
    node_initialization_idx: usize,
    previous_state_available: bool,
    compatible_previous_state_available: bool,
) -> Vec<(usize, &'static str)> {
    let mut disabled = Vec::new();
    for initial_guess_idx in 0..OP_INITIAL_GUESS_CHOICES.len() {
        if !op_startup_indices_compatible(initial_guess_idx, node_initialization_idx) {
            disabled.push((initial_guess_idx, OP_STARTUP_CONFLICT));
        } else if (initial_guess_idx == 1 && !previous_state_available)
            || (initial_guess_idx == 4 && !compatible_previous_state_available)
        {
            disabled.push((
                initial_guess_idx,
                "Run and retain an OP state before selecting this policy",
            ));
        }
    }
    disabled
}

pub(super) fn op_node_initialization_disabled(
    initial_guess_idx: usize,
) -> Vec<(usize, &'static str)> {
    (0..OP_NODE_INITIALIZATION_CHOICES.len())
        .filter(|node_idx| !op_startup_indices_compatible(initial_guess_idx, *node_idx))
        .map(|node_idx| (node_idx, OP_STARTUP_CONFLICT))
        .collect()
}

pub(super) const fn op_startup_indices_compatible(
    initial_guess_idx: usize,
    node_initialization_idx: usize,
) -> bool {
    match initial_guess_idx {
        0 => true,
        1 | 3 | 4 => matches!(node_initialization_idx, 1 | 3),
        2 => matches!(node_initialization_idx, 0 | 2),
        _ => false,
    }
}

/// The temperature row: the three choices side by side, and beside them the
/// value the one choice that states its own is edited in, drawn only while
/// that choice is made.
pub(super) fn op_temperature_row(
    ui: &mut Ui,
    setup: &mut crate::simulation::dialog::OpDialogState,
    policy: QuantityPresentationPolicy,
    locale: UiNumberLocale,
) {
    let mut mode = setup
        .temperature_mode_idx
        .min(OP_TEMPERATURE_CHOICES.len() - 1);
    let choose = |ui: &mut Ui, mode: &mut usize| {
        segmented(
            ui,
            "op-temperature-mode",
            &OP_TEMPERATURE_CHOICES,
            mode,
            SegmentedWidth::Equal,
        )
    };
    let changed = field_cell(ui, OP_FIELD_LABELS[0], None, |ui| choose(ui, &mut mode));
    if changed {
        setup.temperature_mode_idx = mode;
        if mode == 1 {
            setup.temperature = "27".to_owned();
        }
    }
    if setup.temperature_mode_idx != 2 {
        return;
    }
    hinted_quantity_input_row(
        ui,
        OP_FIXED_TEMPERATURE,
        "\u{00b0}C",
        &mut setup.temperature,
        StatedUnit::of("\u{00b0}C"),
        policy,
        locale,
    );
}

/// The user node voltages: the Options page's node sets, counted, and From
/// run… to fill them from an operating point a kept run solved.
fn op_node_voltages_row(ui: &mut Ui, op_context: OpContextAvailability) {
    let count = match op_context.node_sets {
        0 => "No node sets".to_owned(),
        1 => "1 node set".to_owned(),
        n => format!("{n} node sets"),
    };
    field_cell(ui, OP_NODE_VOLTAGES, None, |ui| {
        ui.horizontal(|ui| {
            // The count, a form gap, then the button at the row's height.
            ui.spacing_mut().item_spacing.x = crate::ui::tokens::FORM_ROW_GAP;
            ui.label(count);
            let from = crate::ui::widgets::Button::new("From run\u{2026}")
                .min_height(rspice_ui_kit::widgets::control_height(ui))
                .unavailable(op_context.from_run)
                .show(ui);
            // An open picker follows its button as the form reflows.
            let open = ui.data(|data| {
                data.get_temp::<egui::Pos2>(super::op_from_run_id())
                    .is_some()
            });
            if (from.clicked() && op_context.from_run.is_none()) || open {
                let anchor = from.rect.left_bottom();
                ui.data_mut(|data| data.insert_temp(super::op_from_run_id(), anchor));
            }
        });
    });
}

/// The caption of the row that states the user node voltages.
const OP_NODE_VOLTAGES: &str = "Node voltages";

/// The caption of the row naming the bias file the solve starts from.
pub(in crate::workbench::surfaces::simulate) const OP_BIAS_LOAD: &str = "Start from bias file";

/// The caption of the row naming the bias file the solved point is saved to.
pub(in crate::workbench::surfaces::simulate) const OP_BIAS_SAVE: &str = "Save bias to file";

/// What the bias file's picker offers.
#[cfg(not(target_arch = "wasm32"))]
const BIAS_FILE: crate::io::file_exchange::FileKind = crate::io::file_exchange::FileKind {
    label: "Bias file",
    extensions: &["txt"],
    subject: "The bias file",
    fallback_name: "Bias file",
};

/// Why the bias file cannot be chosen from disk, where it cannot.
#[cfg(not(target_arch = "wasm32"))]
const CHOOSE_UNAVAILABLE: Option<&str> = None;
#[cfg(target_arch = "wasm32")]
const CHOOSE_UNAVAILABLE: Option<&str> = Some("The browser cannot reach the design's folder");

/// The bias files: the one the solve starts from, typed or chosen, and the
/// one the solved point is saved to once the run keeps it. Each is a name
/// from the design's folder (`design`'s), written under the analysis's
/// `.op` as its `.loadbias` or `.savebias` card; a blank name writes none.
pub(in crate::workbench::surfaces::simulate) fn bias_files(
    ui: &mut Ui,
    setup: &mut OpDialogState,
    design: Option<&std::path::Path>,
) {
    field_cell(ui, OP_BIAS_LOAD, None, |ui| {
        ui.horizontal(|ui| {
            let choose = crate::ui::widgets::Button::new("Choose\u{2026}");
            let gap = ui.spacing().item_spacing.x;
            let width = (ui.available_width() - CHOOSE_WIDTH - gap).max(CHOOSE_WIDTH);
            drafts::expect_list(ui);
            mono_input(ui, OP_BIAS_LOAD, &mut setup.bias_load, width);
            let chosen = choose
                .min_width(CHOOSE_WIDTH)
                .min_height(rspice_ui_kit::widgets::control_height(ui))
                .unavailable(CHOOSE_UNAVAILABLE)
                .show(ui);
            if chosen.clicked()
                && CHOOSE_UNAVAILABLE.is_none()
                && let Some(name) = choose_bias_file(design)
            {
                setup.bias_load = name;
            }
        });
    });
    field_cell(ui, OP_BIAS_SAVE, None, |ui| {
        drafts::expect_list(ui);
        mono_input(ui, OP_BIAS_SAVE, &mut setup.bias_save, ui.available_width())
    });
}

/// The width of the bias file's Choose… button.
const CHOOSE_WIDTH: f32 = 84.0;

/// The file the reader picks, named from the design's folder.
#[cfg(not(target_arch = "wasm32"))]
fn choose_bias_file(design: Option<&std::path::Path>) -> Option<String> {
    let path = crate::io::file_exchange::pick_source_path(BIAS_FILE)?;
    Some(name_beside(&path, design))
}

#[cfg(target_arch = "wasm32")]
fn choose_bias_file(_design: Option<&std::path::Path>) -> Option<String> {
    None
}

/// `path` as the form names it: from the design's folder when it lies
/// there, with forward slashes, and whole when it does not.
#[cfg(not(target_arch = "wasm32"))]
fn name_beside(path: &std::path::Path, design: Option<&std::path::Path>) -> String {
    design
        .and_then(std::path::Path::parent)
        .and_then(|folder| path.strip_prefix(folder).ok())
        .map_or_else(
            || path.display().to_string(),
            |relative| relative.to_string_lossy().replace('\\', "/"),
        )
}

/// Render the operating-point fields.
pub(super) fn fields(
    ui: &mut Ui,
    setup: &mut OpDialogState,
    op_context: OpContextAvailability,
    policy: QuantityPresentationPolicy,
    locale: UiNumberLocale,
) {
    setup.ensure_initialized();
    op_temperature_row(ui, setup, policy, locale);
    let initial_guess_disabled = op_initial_guess_disabled(
        setup.node_initialization_idx,
        op_context.previous_state,
        op_context.compatible_previous_state,
    );
    choice_row_with_disabled(
        ui,
        OP_FIELD_LABELS[1],
        &OP_INITIAL_GUESS_CHOICES,
        &mut setup.initial_guess_idx,
        &initial_guess_disabled,
    );
    if setup.initial_guess_idx == 2 {
        op_node_voltages_row(ui, op_context);
    }
    if setup.initial_guess_idx == 4 {
        ui.small("Use the latest saved OP as a starting guess across circuit changes. Node and branch names must still match; each point is solved again.");
    }
    let node_initialization_disabled = op_node_initialization_disabled(setup.initial_guess_idx);
    choice_row_with_disabled(
        ui,
        OP_FIELD_LABELS[2],
        &OP_NODE_INITIALIZATION_CHOICES,
        &mut setup.node_initialization_idx,
        &node_initialization_disabled,
    );
    choice_row(
        ui,
        OP_FIELD_LABELS[3],
        &OP_HOMOTOPY_CHOICES,
        &mut setup.homotopy_idx,
    );
    choice_row(
        ui,
        OP_FIELD_LABELS[4],
        &OP_ANNOTATION_CHOICES,
        &mut setup.annotation_idx,
    );
    choice_row_with_disabled(
        ui,
        OP_FIELD_LABELS[5],
        &OP_DEVICE_DETAIL_CHOICES,
        &mut setup.device_detail_idx,
        if op_context.soa_violations {
            &[]
        } else {
            &[(
                2,
                "Run SOA checks that report warnings or violations before selecting this policy",
            )]
        },
    );
    choice_row(
        ui,
        OP_FIELD_LABELS[6],
        &OP_SAVE_DEVICE_CHOICES,
        &mut setup.save_device_op_idx,
    );
    choice_row(
        ui,
        OP_FIELD_LABELS[7],
        &OP_ACCURACY_CHOICES,
        &mut setup.accuracy_idx,
    );
}
