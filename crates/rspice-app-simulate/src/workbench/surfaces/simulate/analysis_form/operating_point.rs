//! The DC operating-point form: the temperature the point is solved at, the
//! startup policy that reaches it, and what the solved point reports.
//!
//! Two of its rows exclude each other. An initial guess and a node
//! initialization that cannot both be honoured is not a configuration the
//! engine has, so each row greys the combinations the other rules out rather
//! than letting the pair be set and then refused at preflight.

use egui::Ui;

use crate::simulation::dialog::OpDialogState;

use super::{
    OpContextAvailability, choice_row, choice_row_with_disabled, field_cell, mono_input,
    value_width,
};
use crate::ui::widgets::{SegmentedWidth, segmented};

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

/// Where the point's temperature comes from: the run set's temperature axis
/// (27 °C when it has none), the nominal 27 °C whatever the run set says, or
/// the value the next field states.
pub(super) const OP_TEMPERATURE_CHOICES: [&str; 3] =
    ["Follow run set", "Nominal 27 \u{00b0}C", "Fixed"];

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
    let value = |ui: &mut Ui, temperature: &mut String| {
        mono_input(ui, OP_FIXED_TEMPERATURE, temperature, value_width(ui))
    };
    field_cell(ui, OP_FIXED_TEMPERATURE, Some("\u{00b0}C"), |ui| {
        value(ui, &mut setup.temperature)
    });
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
            ui.label(count);
            let from = crate::ui::widgets::Button::new("From run\u{2026}")
                .unavailable(op_context.from_run)
                .show(ui);
            if from.clicked() && op_context.from_run.is_none() {
                let anchor = from.rect.left_bottom();
                ui.data_mut(|data| data.insert_temp(super::op_from_run_id(), anchor));
            }
        });
    });
}

/// The caption of the row that states the user node voltages.
const OP_NODE_VOLTAGES: &str = "Node voltages";

/// Render the operating-point fields.
pub(super) fn fields(ui: &mut Ui, setup: &mut OpDialogState, op_context: OpContextAvailability) {
    setup.ensure_initialized();
    op_temperature_row(ui, setup);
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
