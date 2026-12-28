//! `.sens` and `.tf` answer how the operating point moves. A Gummel-Poon
//! transistor's base resistance moves with it (RBM, with IRB or without), so
//! both have to agree with operating points solved again on either side.
use rspice_core::engine::SensitivityCardResult;
use rspice_core::netlist::AnalysisCommand;
use rspice_core::{Engine, Netlist, NoAbort, SimulationConfig};

/// The base supply, the collector resistor and the settings that are moved.
const NAMES: [&str; 6] = ["VB", "RC", "T:BF", "T:RB", "T:RBM", "T:IKF"];
const VALUES: [f64; 6] = [0.8, 100.0, 232.0, 90.0, 1.45, 0.24];

/// Two transistors in saturation, the second one's base fed by the first.
fn circuit(polarity: &str, law: &str, values: [f64; 6]) -> String {
    let sign = if polarity == "NPN" { 1.0 } else { -1.0 };
    let [vb, rc, bf, rb, rbm, ikf] = values;
    format!(
        "Base resistance\n.options reltol=1e-9 vntol=1e-14 abstol=1e-18\n\
         .model T {polarity}(IS=4.56f BF={bf:.17e} VAF=101 IKF={ikf:.17e} ISE=1f NE=1.357 BR=4\n\
         + RB={rb:.17e} RBM={rbm:.17e} {law} RE=55m RC=220m)\n\
         VB b 0 {:.17e}\nVC cc 0 {}\nRC cc c {rc:.17e}\nQ1 c b 0 T\n\
         R2 c b2 1k\nRB2 cc b2 4.3k\nRC2 cc d 1k\nQ2 d b2 0 T\n",
        sign * vb,
        sign * 5.0,
    )
}

#[cfg_attr(target_arch = "wasm32", wasm_bindgen_test::wasm_bindgen_test)]
#[cfg_attr(not(target_arch = "wasm32"), test)]
fn slopes_of_the_operating_point_follow_the_base_resistance() {
    let engine = Engine::try_new(SimulationConfig::default()).unwrap();
    for (polarity, law) in [
        ("NPN", "IRB=20u"),
        ("NPN", ""),
        ("PNP", "IRB=20u"),
        ("PNP", ""),
    ] {
        let solve = |values| {
            let deck = circuit(polarity, law, values) + ".end\n";
            let result = engine.run_dc_op(&Netlist::parse(&deck).unwrap()).unwrap();
            (
                result.try_voltage_named("d").unwrap(),
                result.branch_current_named("VB").unwrap(),
            )
        };
        let slopes: Vec<(f64, f64)> = (0..NAMES.len())
            .map(|moved| {
                let sign = if polarity == "PNP" && moved == 0 {
                    -1.0
                } else {
                    1.0
                };
                let [near, far] = [1e-4, 2e-4].map(|step| {
                    let [above, below] = [step, -step].map(|step| {
                        let mut values = VALUES;
                        values[moved] *= 1.0 + step;
                        solve(values)
                    });
                    let span = 2.0 * step * sign * VALUES[moved];
                    ((above.0 - below.0) / span, (above.1 - below.1) / span)
                });
                // A central difference is off by the square of its step;
                // two of them cancel that.
                ((4.0 * near.0 - far.0) / 3.0, (4.0 * near.1 - far.1) / 3.0)
            })
            .collect();
        let body = circuit(polarity, law, VALUES);
        let netlist = Netlist::parse(&format!("{body}.sens V(d)\n.end\n")).unwrap();
        let card = (netlist.analyses.iter())
            .find(|card| matches!(card, AnalysisCommand::Sensitivity { .. }))
            .unwrap();
        let SensitivityCardResult::Dc(sens) = engine
            .run_sensitivity_from_card_with_abort(&netlist, card, &NoAbort)
            .unwrap()
        else {
            panic!("a .sens card without AC is a DC sensitivity")
        };
        let close = |what: &str, actual: f64, slope: f64| {
            assert!(
                (actual / slope - 1.0).abs() < 1e-5,
                "{polarity} {law} {what}: {actual:e}, the operating point moves by {slope:e}"
            );
        };
        for (name, slope) in NAMES.iter().zip(&slopes) {
            close(name, sens.get(name).unwrap().absolute, slope.0);
        }
        let transfer = engine
            .run_transfer_function_with_abort(&netlist, "d", None, false, "VB", &NoAbort)
            .unwrap();
        close(".tf gain", transfer.gain, slopes[0].0);
        close(".tf input", transfer.input_impedance, -1.0 / slopes[0].1);
    }
}
