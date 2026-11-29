//! The pole-zero form: the two port pairs the transfer is taken between, and
//! which of its roots are reported.

use egui::Ui;

use rspice_simulation_contract::design_names::DesignNameKind;

use crate::simulation::dialog::PzDialogState;

use super::{FormNames, choice_row, design_name_row};

/// Render the pole-zero fields.
pub(super) fn fields(ui: &mut Ui, setup: &mut PzDialogState, names: FormNames<'_>) {
    design_name_row(
        ui,
        "Input +",
        DesignNameKind::Net,
        false,
        &mut setup.input_pos,
        names,
    );
    design_name_row(
        ui,
        "Input −",
        DesignNameKind::Net,
        false,
        &mut setup.input_neg,
        names,
    );
    design_name_row(
        ui,
        "Output +",
        DesignNameKind::Net,
        false,
        &mut setup.output_pos,
        names,
    );
    design_name_row(
        ui,
        "Output −",
        DesignNameKind::Net,
        false,
        &mut setup.output_neg,
        names,
    );
    choice_row(ui, "Transfer", &["V", "I"], &mut setup.transfer_idx);
    choice_row(
        ui,
        "Roots",
        &["both", "poles", "zeros"],
        &mut setup.analysis_idx,
    );
}
