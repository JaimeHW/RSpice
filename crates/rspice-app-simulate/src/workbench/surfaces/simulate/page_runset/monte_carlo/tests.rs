//! The statistical parameters table's Sigma column.

use rspice_simulation_contract::run_set::{
    StatisticalDistribution, StatisticalParameter, VariesIn,
};

use super::sigma_column;
use crate::workbench::simulate::test_host::SimulateTestHost;

fn row(parameter: &str, card: &str, sigma: f64, percent: bool) -> StatisticalParameter {
    StatisticalParameter {
        id: format!("{parameter}-{card}"),
        parameter: parameter.into(),
        model: Some(card.into()),
        file: "devices.lib".into(),
        distribution: StatisticalDistribution::Gaussian,
        sigma,
        percent,
        varies_in: VariesIn::Process,
    }
}

/// An absolute sigma reads in its parameter's unit, which the card's device
/// type and level give: a level-1 MOSFET's VTO in volts. A relative sigma
/// stays a percentage, and a card the parameter table does not hold, here a
/// level-49 MOSFET, leaves the sigma with its prefix alone.
#[test]
fn a_vto_row_s_sigma_carries_volts() {
    let mut harness = SimulateTestHost::harness();
    let model = &mut harness.model;
    let library = model
        .model_library_manager
        .load_library_bytes(
            "devices.lib",
            b".model nch NMOS (VTO=0.7 KP=2e-5)\n.model nbsim NMOS (LEVEL=49 VTH0=0.5)\n".to_vec(),
            None,
        )
        .expect("the file loads");
    model.sim_setup.model_bindings = vec![
        model
            .model_library_manager
            .simulation_plan_binding(&library)
            .expect("the file binds"),
    ];
    let sigmas = sigma_column(
        model,
        &[
            row("vto", "nch", 0.0042, false),
            row("kp", "nch", 2.5, true),
            row("vth0", "nbsim", 0.0042, false),
        ],
        4,
    );
    assert_eq!(sigmas, ["4.2 mV", "2.5 %", "4.2m"]);
}
