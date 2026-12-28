//! What an AC or noise sweep steps: frequency across a band, or the
//! temperature or one of the test's design variables at one frequency, each
//! value solved at its own operating point.

use egui::Ui;

use rspice_simulation_contract::small_signal_sweep::VariableSweep;

use super::{
    FormNames, NameRow, QuantityPresentationPolicy, SWEEP_KINDS, UiNumberLocale, choice_row,
    input_row, offered_name_row, quantity_input_row, sweep_point_field_label,
};
use crate::quantity::StatedUnit;

/// What the Sweep row offers, in its order.
const SWEEPS: [&str; 3] = ["Frequency", "Temperature", "Design variable"];

/// The Sweep row, and while it steps a variable, that sweep's rows: the
/// variable, the one frequency, and the range. Returns whether the sweep
/// steps frequency, whose band rows the caller draws.
pub(super) fn rows(
    ui: &mut Ui,
    over: &mut Option<VariableSweep>,
    names: FormNames<'_>,
    policy: QuantityPresentationPolicy,
    locale: UiNumberLocale,
) -> bool {
    let current = match over {
        None => 0,
        Some(sweep) if sweep.is_temperature() => 1,
        Some(_) => 2,
    };
    let mut index = current;
    if choice_row(ui, "Sweep", &SWEEPS, &mut index) && index != current {
        // The frequency typed for one variable stays for the next.
        let frequency = over.as_ref().map(|sweep| sweep.frequency.clone());
        *over = match index {
            0 => None,
            1 => Some(VariableSweep::temperature()),
            _ => Some(VariableSweep::of_variable(
                names.variables.first().map_or("", String::as_str),
            )),
        };
        if let (Some(sweep), Some(frequency)) = (over.as_mut(), frequency) {
            sweep.frequency = frequency;
        }
    }
    let Some(sweep) = over else {
        return true;
    };
    if !sweep.is_temperature() {
        let name = sweep.variable.trim().to_owned();
        let stale = (!name.is_empty()
            && !names
                .variables
                .iter()
                .any(|variable| variable.eq_ignore_ascii_case(&name)))
        .then(|| format!("{name} is not one of the test's design variables"));
        offered_name_row(
            ui,
            "Variable",
            None,
            &mut sweep.variable,
            NameRow {
                offered: names.variables,
                list: false,
                stale,
                pick: None,
                repeat: false,
                empty: "The test has no design variables".to_owned(),
                notes: &[],
            },
            ui.is_enabled(),
        );
    }
    quantity_input_row(
        ui,
        "Frequency",
        &mut sweep.frequency,
        StatedUnit::of("Hz"),
        policy,
        locale,
    );
    if sweep.is_temperature() {
        for (label, value) in [("Start", &mut sweep.start), ("Stop", &mut sweep.stop)] {
            let unit = StatedUnit::of("\u{00b0}C");
            quantity_input_row(ui, label, value, unit, policy, locale);
        }
    } else {
        input_row(ui, "Start", &mut sweep.start);
        input_row(ui, "Stop", &mut sweep.stop);
    }
    input_row(
        ui,
        sweep_point_field_label(sweep.spacing),
        &mut sweep.points,
    );
    choice_row(ui, "Spacing", SWEEP_KINDS, &mut sweep.spacing);
    false
}
