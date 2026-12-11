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
/// stays a percentage. A level-49 MOSFET's VTH0 reads in volts too, from
/// its own level's table, and a parameter its card's table does not hold
/// leaves the sigma with its prefix alone.
#[test]
fn a_vto_row_s_sigma_carries_volts() {
    let mut harness = SimulateTestHost::harness();
    let model = &mut harness.model;
    model
        .model_library_manager
        .load_library_bytes(
            "devices.lib",
            b".model nch NMOS (VTO=0.7 KP=2e-5)\n.model nbsim NMOS (LEVEL=49 VTH0=0.5)\n".to_vec(),
            None,
        )
        .expect("the file loads");
    let sigmas = sigma_column(
        model,
        &[
            row("vto", "nch", 0.0042, false),
            row("kp", "nch", 2.5, true),
            row("vth0", "nbsim", 0.0042, false),
            row("xvth", "nbsim", 0.0042, false),
        ],
        4,
    );
    assert_eq!(sigmas, ["4.2 mV", "2.5 %", "4.2 mV", "4.2m"]);
}
