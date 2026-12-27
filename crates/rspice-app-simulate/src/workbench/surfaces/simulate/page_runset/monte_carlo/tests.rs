//! The statistical parameters table's Sigma column.

use rspice_simulation_contract::run_set::{
    StatisticalDistribution, StatisticalParameter, VariesIn,
};

use super::{OpenSigma, commit_sigma, sigma_column, sigma_written};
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

/// A sigma is typed as its cell shows it.
#[test]
fn a_sigma_is_read_in_its_parameter_s_unit() {
    let mut harness = SimulateTestHost::harness();
    harness
        .model
        .model_library_manager
        .load_library_bytes(
            "devices.lib",
            b".model nch NMOS (VTO=0.7 KP=2e-5)\n".to_vec(),
            None,
        )
        .expect("the file loads");
    let vto = row("vto", "nch", 0.0042, false);
    harness.model.sim_setup.run_set.monte_carlo.parameters = vec![vto.clone()];
    assert_eq!(sigma_written(&vto, &harness.cx()), "4.2 mV");
    for (text, sigma, percent) in [
        ("5 mV", 5e-3, false),
        ("6m", 6e-3, false),
        ("7 %", 7.0, true),
    ] {
        let typed = OpenSigma {
            row: vto.id.clone(),
            text: text.to_owned(),
            focus: false,
            refused: None,
        };
        commit_sigma(&mut harness.cx(), &typed).expect(text);
        let row = &harness.model.sim_setup.run_set.monte_carlo.parameters[0];
        assert_eq!((row.sigma, row.percent), (sigma, percent), "{text}");
    }
}
