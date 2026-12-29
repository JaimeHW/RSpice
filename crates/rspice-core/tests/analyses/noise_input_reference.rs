//! Independent unit-source noise referral; ordinary AC observations remain intact.
use rspice_core::NoAbort;
use rspice_core::analysis::noise::{NoiseInputQuantity, NoiseResult, PhysicalConstants};
use rspice_core::{Engine, Netlist, SimulationConfig, SpiceDialect};

fn relative(actual: f64, expected: f64) {
    assert!(
        (actual - expected).abs() <= expected.abs() * 1e-9,
        "{actual:e} != {expected:e}"
    );
}

fn engine(dialect: SpiceDialect) -> Engine {
    Engine::new(SimulationConfig {
        spice_dialect: dialect,
        ..SimulationConfig::default()
    })
}

fn noise(engine: &Engine, deck: &str, source: &str) -> Vec<NoiseResult> {
    let netlist = Netlist::parse(deck).unwrap();
    let frequencies = [10.0, 1e3, 1e5];
    let ac = engine.run_ac(&netlist, &frequencies).unwrap();
    let result = engine
        .run_noise_named_with_input_source_and_abort(
            &netlist,
            "out",
            Some("ref"),
            source,
            &frequencies,
            300.15,
            &NoAbort,
        )
        .unwrap();
    for (point, ac) in result.iter().zip(ac) {
        assert_eq!(point.node_names, ac.node_names);
        assert_eq!(point.branch_names, ac.branch_names);
        for (actual, expected) in point
            .voltages
            .iter()
            .chain(&point.currents)
            .zip(ac.voltages.iter().chain(&ac.currents))
        {
            assert!(
                (*actual - *expected).norm() <= 1e-12 * expected.norm().max(1e-20),
                "retained AC {actual:?} != {expected:?}"
            );
        }
    }
    result
}

#[cfg_attr(target_arch = "wasm32", wasm_bindgen_test::wasm_bindgen_test)]
#[cfg_attr(not(target_arch = "wasm32"), test)]
fn parallel_metered_paths_keep_the_differential_transfer_and_noise_reference() {
    let engine = Engine::default();
    for (feed, count, r, drive, load) in [
        ("G1 0 out in 0 1u", 3, 1e-9, 1e-6, 0.),
        ("RL in out 1Meg", 5, 1e-9, 0.5e-6, 0.5e-6),
        ("RL in out 1Meg\nV2 ref 0 0", 5, 1e-9, 1e-6, 1e-6),
        (
            "G1 0 out in 0 1u\nRout out 0 10",
            3,
            1e-5,
            1e-5 / (1e6 + 10.),
            1. / (1e6 + 10.),
        ),
        (
            "G1 0 out in 0 1u\nRout 0 out 1\n.options device zeroresistancetol=1",
            5,
            0.1,
            1e-6 / (1e6 + 1.),
            1. / (1e6 + 1.),
        ),
    ] {
        let links = (0..count)
            .map(|i| format!("R{i} out z{i} {r}\nRB{i} z{i} ref {r}\n"))
            .collect::<String>();
        let deck = format!("Parallel paths\nV1 in 0 AC 1\n{feed}\nR0ref ref 0 1Meg\n{links}.end");
        // The feed's Norton equivalent at the port gives the current
        // per input volt and its shunt conductance.
        let path = 2. * r / count as f64;
        let resistance = path / (1. + path * load);
        let gain = resistance * drive;
        let thermal = 4. * 1.380649e-23 * 300.15 * resistance;
        for point in noise(&engine, &deck, "V1") {
            relative(point.input_gain_magnitude, gain);
            relative(point.output_noise_density, thermal);
            relative(point.input_referred_density, thermal / gain / gain);
        }
        let netlist = Netlist::parse(&deck).unwrap();
        let xf = engine
            .run_swept_transfer_function_with_abort(
                &netlist,
                "ref",
                Some("out"),
                false,
                &[1e3],
                &NoAbort,
            )
            .unwrap();
        relative(xf.sources[0].transfer[0].re, -gain);
    }
}

#[cfg_attr(target_arch = "wasm32", wasm_bindgen_test::wasm_bindgen_test)]
#[cfg_attr(not(target_arch = "wasm32"), test)]
fn controlled_observations_keep_the_metered_path_gain_and_polarity() {
    let engine = Engine::default();
    // One third of the injected microamp passes through the sense source.
    // The output load cannot return current to the sensed network.
    let current = 1e-6 / 3.;
    let drop = current * 2e-9;
    for (sensor, reference, control, sign, gain) in [
        ("out nz", "0", "E1 y 0 out ref 1", 1., drop),
        ("nz out", "0", "E1 y 0 out ref -1k", -1., -1e3 * drop),
        ("out nz", "0", "G2 0 y out ref 100u", 1., drop),
        ("out nz", "0", "H1 y 0 Vsen 10k", 1., current * 1e4),
        ("nz out", "0", "F1 y 0 Vsen 1", -1., current * 1e4),
        ("out nz", "0", "F1 y 0 Vsen 1", 1., -current * 1e4),
        ("out nz", "r", "E1 y r out ref 1\nRy r 0 71", 1., drop),
        ("out nz", "ref", "E1 y ref out ref 1", 1., drop),
        (
            "out nz",
            "ref",
            "E1 y ref out ref -100\nCy y ref 100u",
            1.,
            -100. * drop,
        ),
        ("out nz", "ref", "G2 ref y out ref 1k", 1., 1e7 * drop),
        ("nz out", "ref", "H1 y ref Vsen 10k", -1., -current * 1e4),
    ] {
        let deck = format!(
            "Metered transfer\nV1 in 0 AC 1\nG1 0 out in 0 1u\nRg ref 0 1Meg\n\
             Vsen {sensor} 0\nRA0 nz z0 1n\nRB0 z0 ref 1n\nRA1 out z1 1n\n\
             RB1 z1 ref 1n\nRA2 out z2 1n\nRB2 z2 ref 1n\n{control}\nRl y {reference} 10k\n.end"
        );
        let netlist = Netlist::parse(&deck).unwrap();
        for (name, branch, expected) in [("y", false, gain), ("Vsen", true, sign * current)] {
            let result = engine
                .run_swept_transfer_function_with_abort(
                    &netlist,
                    name,
                    (!branch && reference != "0").then_some(reference),
                    branch,
                    &[1e3, 1e6],
                    &NoAbort,
                )
                .unwrap();
            assert_eq!(result.sources[0].transfer.len(), 2);
            for transfer in &result.sources[0].transfer {
                relative(transfer.re, expected);
                assert!(transfer.im.abs() <= 1e-9 * expected.abs());
            }
        }
        for point in noise(&engine, &deck, "V1") {
            relative(point.input_gain_magnitude, drop);
            relative(
                point.output_noise_density,
                4. * 1.380649e-23 * 300.15 * 2e-9 / 3.,
            );
        }
    }
}

#[cfg_attr(target_arch = "wasm32", wasm_bindgen_test::wasm_bindgen_test)]
#[cfg_attr(not(target_arch = "wasm32"), test)]
fn metered_outputs_preserve_the_sensed_branch_current() {
    use rspice_core::Complex64;

    let engine = Engine::default();
    let omega = std::f64::consts::TAU * 1e3;
    let capacitor = Complex64::new(0., omega * 1e-9);
    // Only the input shunt can divert current from the three paths.
    // The controlled output returns through its own parallel load.
    for (resistance, capacitance, output, shunt) in [
        (1e-6, 1e-12, "G2 ref y out ref 100u", Complex64::ZERO),
        (1e-3, 2.2e-12, "G2 ref y out ref 50m", Complex64::ZERO),
        (
            1e-9,
            1e-12,
            "F1 y ref RA0 1\nCy y ref 1e-5",
            Complex64::ZERO,
        ),
        (
            1e-9,
            1e-12,
            "G2 ref y out ref 100m\nRout out 0 100",
            0.01.into(),
        ),
        (1e-6, 1e-12, "G2 ref y out ref 1\nCout out 0 1n", capacitor),
        (
            1e-3,
            1e-12,
            "G2 ref y out ref 10m\nRout out 0 1k",
            0.001.into(),
        ),
    ] {
        let paths = (0..3)
            .map(|i| format!("RA{i} out z{i} {resistance}\nRB{i} z{i} ref {resistance}\n"))
            .collect::<String>();
        let deck = format!(
            "Metered output\nV1 in 0 AC 1\nG1 0 out in 0 1u\nRg ref 0 1Meg\nC1 ref 0 {capacitance}\n\
             .options device zeroresistancetol=1\n{paths}{output}\nRl y ref 10k\n.end"
        );
        let result = engine
            .run_swept_transfer_function_with_abort(
                &Netlist::parse(&deck).unwrap(),
                "RA0",
                None,
                true,
                &[1e3],
                &NoAbort,
            )
            .unwrap();
        let current = result.sources[0].transfer[0];
        let reference = Complex64::new(1e-6, omega * capacitance);
        let load = 2. * resistance / 3. + Complex64::ONE / reference;
        let expected = (1e-6 / 3.) / (Complex64::ONE + shunt * load);
        relative(current.re, expected.re);
        if shunt == Complex64::ZERO {
            assert!(current.im.abs() <= 1e-9 * current.re.abs());
        } else {
            relative(current.im, expected.im);
        }
    }
}

#[cfg_attr(target_arch = "wasm32", wasm_bindgen_test::wasm_bindgen_test)]
#[cfg_attr(not(target_arch = "wasm32"), test)]
fn parallel_feeds_keep_the_grounded_voltage_under_a_differential_drive() {
    // The net drive into the grounded load is zero. The three parallel
    // paths drop one millivolt and their combined resistance still adds
    // to the thermal resistance seen at the output.
    for g in [1e-6, 1e-15] {
        let deck = Netlist::parse(&format!(
            "parallel feeds\nI1 a out AC 1\nC1 a 0 1f\nR1 a 0 {r}\n\
             R2 out m1 1.5m\nR3 m1 a 1.5m\nR4 out m2 1.5m\nR5 m2 a 1.5m\n\
             R6 out m3 1.5m\nR7 m3 a 1.5m\n.end",
            r = 1. / g
        ))
        .unwrap();
        let result = Engine::default()
            .run_noise_named_with_input_source_and_abort(
                &deck,
                "out",
                None,
                "I1",
                &[1.],
                300.15,
                &NoAbort,
            )
            .unwrap();
        let point = &result[0];
        relative(point.input_gain_magnitude, 1e-3);
        let b = std::f64::consts::TAU * 1e-15;
        let real = 1e-3 + g / (g * g + b * b);
        relative(
            point.output_noise_density,
            4. * PhysicalConstants::CODATA_2018.boltzmann * 300.15 * real,
        );
    }
}

#[cfg_attr(target_arch = "wasm32", wasm_bindgen_test::wasm_bindgen_test)]
#[cfg_attr(not(target_arch = "wasm32"), test)]
fn a_resistive_feed_preserves_the_grounded_rc_load_and_its_noise() {
    let engine = Engine::default();
    for (feed, resistance) in [("R1 out a 10", 10.), ("R1 out b 10\nR2 b a 10", 20.)] {
        let deck = Netlist::parse(&format!(
            "weak return\nI1 0 out AC 1\n{feed}\nC1 a 0 1f\nR3 a 0 1e10\n.end"
        ))
        .unwrap();
        let b = std::f64::consts::TAU * 1e-15;
        let real = resistance + 1e-10 / (1e-20 + b * b);
        let noise = engine
            .run_noise_named_with_input_source_and_abort(
                &deck,
                "out",
                None,
                "I1",
                &[1.],
                300.15,
                &NoAbort,
            )
            .unwrap();
        let out = noise[0]
            .node_names
            .iter()
            .position(|n| n.eq_ignore_ascii_case("out"))
            .unwrap();
        relative(noise[0].voltages[out].re, real);
        relative(noise[0].voltages[out].im, -b / (1e-20 + b * b));
        relative(
            noise[0].output_noise_density,
            4. * PhysicalConstants::CODATA_2018.boltzmann * 300.15 * real,
        );
    }
}

#[cfg_attr(target_arch = "wasm32", wasm_bindgen_test::wasm_bindgen_test)]
#[cfg_attr(not(target_arch = "wasm32"), test)]
fn winding_loss_sets_ac_power_and_thermal_noise_near_parallel_resonance() {
    resonator_noise(1e6, 6.283185307179586e-6, 2.5330295908051415e-11);
    resonator_noise(1e3, 6.283185307179586e-12, 2.533029590805142e-5);
}

fn resonator_noise(frequency: f64, r: f64, c: f64) {
    // For a unit current the power is R / |1 - X B + j R B|²,
    // where X and B are the winding reactance and capacitor susceptance.
    let omega = std::f64::consts::TAU * frequency;
    let (x, b) = (omega * 1e-3, omega * c);
    let loss = r / ((-x).mul_add(b, 1.0).powi(2) + (r * b).powi(2));
    let expected = 4.0 * PhysicalConstants::CODATA_2018.boltzmann * 300.15 * loss;
    let engine = Engine::default();
    for winding in [
        format!("L1 out 0 1m Rser={r} Rpar=0"),
        format!("R1 out a {r}\nL1 a 0 1m"),
    ] {
        let deck = Netlist::parse(&format!(
            "resonator\nI1 0 out AC 1\n{winding}\nC1 out 0 {c}\n.end"
        ))
        .unwrap();
        let ac = engine.run_ac(&deck, &[frequency]).unwrap();
        let out = ac[0]
            .node_names
            .iter()
            .position(|name| name.eq_ignore_ascii_case("out"))
            .unwrap();
        relative(ac[0].voltages[out].re, loss);
        let noise = engine
            .run_noise_named_with_input_source_and_abort(
                &deck,
                "out",
                None,
                "I1",
                &[frequency],
                300.15,
                &NoAbort,
            )
            .unwrap();
        relative(noise[0].output_noise_density, expected);
        relative(noise[0].contributions[0].output_contribution, expected);
    }
}

#[cfg_attr(target_arch = "wasm32", wasm_bindgen_test::wasm_bindgen_test)]
#[cfg_attr(not(target_arch = "wasm32"), test)]
fn series_lead_noise_includes_the_drive_at_the_inner_terminal() {
    // With X B = 1/2 the coil current is two amperes in the adjoint
    // to working precision. The resistor carries only one ampere.
    let r = 6e-12;
    let c = 0.5 / ((std::f64::consts::TAU * 1e3).powi(2) * 1e-3);
    let deck = Netlist::parse(&format!(
        "inner terminal\nI1 0 out AC 1\nR1 a out {r}\nL1 a 0 1m\nC1 out 0 {c}\n.end"
    ))
    .unwrap();
    let noise = Engine::default()
        .run_noise_named_with_input_source_and_abort(
            &deck,
            "a",
            None,
            "I1",
            &[1e3],
            300.15,
            &NoAbort,
        )
        .unwrap();
    relative(
        noise[0].output_noise_density,
        4.0 * PhysicalConstants::CODATA_2018.boltzmann * 300.15 * r,
    );
}

#[cfg_attr(target_arch = "wasm32", wasm_bindgen_test::wasm_bindgen_test)]
#[cfg_attr(not(target_arch = "wasm32"), test)]
fn norton_output_power_is_independent_of_the_selected_input() {
    // The equal returns split the current from R2. The parallel 1 ohm
    // branch retains that drop when the two terminal gains round together.
    let deck = Netlist::parse(
        "parallel noise\nI1 0 out AC 1\nI2 a out AC 1\nR1 out a 1 noiseless\n\
         R2 out a 1e18\nR3 a 0 1e18 noiseless\nR4 out 0 1e18 noiseless\n.end",
    )
    .unwrap();
    let expected = PhysicalConstants::CODATA_2018.boltzmann * 300.15 / 1e18;
    for (input, gain) in [("I1", 5e17), ("I2", 0.5)] {
        let result = Engine::default()
            .run_noise_named_with_input_source_and_abort(
                &deck,
                "out",
                None,
                input,
                &[1e3],
                300.15,
                &NoAbort,
            )
            .unwrap();
        let point = &result[0];
        relative(point.output_noise_density, expected);
        relative(point.input_referred_density, expected / gain / gain);
        relative(point.contributions[0].output_contribution, expected);
    }
}

#[cfg_attr(target_arch = "wasm32", wasm_bindgen_test::wasm_bindgen_test)]
#[cfg_attr(not(target_arch = "wasm32"), test)]
fn differential_referral_keeps_the_imposed_voltage_and_thermal_noise() {
    use rspice_core::config::NoiseReference;
    // R2 || (R5 + R6) is 2e18/3 ohms. With R1, R3 and R4 in the loop,
    // the unit current transfer is 1 / (2 + 5e18/3). The observed port
    // resistance is R4 in parallel with the rest of that loop.
    let deck = "Bridge\nI1 a b 0 AC 2\nR1 a b 1\nR2 a out 1e18\nR3 b ref 1e18\n\
                VB out mid 0 AC 3e-19\nR4 mid ref 1\nR5 a 0 1e18\nR6 out 0 1e18\n.end\n";
    let gain = 1. / (2. + 5e18 / 3.);
    let resistance = 1. - gain;
    let thermal = 4. * 1.380649e-23 * 300.15 * resistance;
    for (noise_reference, expected) in [
        (NoiseReference::UnitSource, gain),
        (NoiseReference::AcOutput, 2. * gain - 3e-19 * resistance),
    ] {
        let engine = Engine::new(SimulationConfig {
            noise_reference,
            ..Default::default()
        });
        for point in noise(&engine, deck, "I1") {
            relative(point.input_gain_magnitude, expected);
            relative(point.output_noise_density, thermal);
            relative(point.input_referred_density, thermal / expected / expected);
        }
    }
}

#[cfg_attr(target_arch = "wasm32", wasm_bindgen_test::wasm_bindgen_test)]
#[cfg_attr(not(target_arch = "wasm32"), test)]
fn differential_noise_keeps_series_and_shunt_power() {
    // Isolate the source arm. R4's much larger thermal power would hide
    // a lost input contribution in the total. F1 doubles the current of
    // R1 including its fluctuations, quadrupling the equivalent PSD.
    for (arm, resistance, density) in [
        ("R1 a b 1", 1., 1.),
        ("R1 a b 1\nF1 a b R1 1", 0.5, 4.),
        ("R1 a b 1 noiseless\nR01 a b 1e9", 1. / (1. + 1e-9), 1e-9),
    ] {
        let deck = format!(
            "Bridge\nI1 a b 0 AC 1\n{arm}\nR2 a out 1e18 noiseless\nR3 b ref 1e18 noiseless\n\
             R4 out ref 1 noiseless\nR5 a 0 1e18 noiseless\nR6 out 0 1e18 noiseless\n.end\n"
        );
        let gain = resistance / (1. + resistance + 5e18 / 3.);
        let input = 4. * 1.380649e-23 * 300.15 * density;
        for point in noise(&Engine::default(), &deck, "I1") {
            relative(point.input_gain_magnitude, gain);
            relative(point.output_noise_density, input * gain * gain);
            relative(point.input_referred_density, input);
        }
    }
}

#[cfg_attr(target_arch = "wasm32", wasm_bindgen_test::wasm_bindgen_test)]
#[cfg_attr(not(target_arch = "wasm32"), test)]
fn unit_voltage_referral_ignores_authored_amplitudes_phases_and_other_drives() {
    for (dialect, boltzmann) in [
        (SpiceDialect::BestAvailable, 1.380649e-23),
        (
            SpiceDialect::Ngspice,
            PhysicalConstants::CODATA_2018.boltzmann,
        ),
        (SpiceDialect::Xyce, PhysicalConstants::CODATA_2018.boltzmann),
    ] {
        for (amplitude, phase, other) in [(0.0, 0.0, 0.0), (2.0, -40.0, 7e-4), (2e-6, 170.0, 3e-4)]
        {
            let deck = format!(
                "Unit voltage noise\nVIN in ref DC 0 AC {amplitude} {phase}\nVREF ref 0 DC 0 AC 0.3 60\nITRIM out ref DC 0 AC {other} 37\nR1 in out 1k\nC1 out ref 1u\n.end\n"
            );
            for point in noise(&engine(dialect), &deck, "vin") {
                let gain = 1.0 / (1.0 + (std::f64::consts::TAU * point.frequency * 1e-3).powi(2));
                assert_eq!(point.input_quantity, Some(NoiseInputQuantity::Voltage));
                relative(point.input_gain_squared, gain);
                relative(
                    point.output_noise_density,
                    4.0 * boltzmann * 300.15 * 1e3 * gain,
                );
                relative(point.input_referred_density, 4.0 * boltzmann * 300.15 * 1e3);
            }
        }
    }
}

#[cfg_attr(target_arch = "wasm32", wasm_bindgen_test::wasm_bindgen_test)]
#[cfg_attr(not(target_arch = "wasm32"), test)]
fn unit_current_referral_uses_both_terminals_and_preserves_ampere_density() {
    for (dialect, boltzmann) in [
        (SpiceDialect::BestAvailable, 1.380649e-23),
        (
            SpiceDialect::Ngspice,
            PhysicalConstants::CODATA_2018.boltzmann,
        ),
        (SpiceDialect::Xyce, PhysicalConstants::CODATA_2018.boltzmann),
    ] {
        for terminals in ["ref out", "out ref"] {
            for (amplitude, phase) in [(0.0, 0.0), (2e-6, 83.0), (7.0, -170.0)] {
                let deck = format!(
                    "Unit current noise\nIIN {terminals} DC 0 AC {amplitude} {phase}\nVREF ref 0 DC 0 AC 0.3 60\nITRIM out ref DC 0 AC 0.2u 37\nR1 out ref 1k\nC1 out ref 1u\n.end\n"
                );
                for point in noise(&engine(dialect), &deck, "iin") {
                    let gain =
                        1e6 / (1.0 + (std::f64::consts::TAU * point.frequency * 1e-3).powi(2));
                    assert_eq!(point.input_quantity, Some(NoiseInputQuantity::Current));
                    relative(point.input_gain_squared, gain);
                    relative(point.input_referred_density, 4.0 * boltzmann * 300.15 / 1e3);
                }
            }
        }
    }
}

#[cfg_attr(target_arch = "wasm32", wasm_bindgen_test::wasm_bindgen_test)]
#[cfg_attr(not(target_arch = "wasm32"), test)]
fn hierarchical_inputs_use_unit_transfer_even_when_full_ac_output_cancels() {
    for (source, devices, gain) in [
        (
            "x1.vin",
            "VIN in ref DC 0 AC 2\nR1 in out 1k\nITRIM out ref DC 0 AC 2m",
            1.0,
        ),
        (
            "x1.iin",
            "IIN ref out DC 0 AC 2m\nR1 out ref 1k\nITRIM out ref DC 0 AC 2m",
            1e6,
        ),
    ] {
        let deck = format!(
            "Cancelled ordinary AC\nX1 out ref input\nVREF ref 0 0\n.subckt input out ref\n{devices}\n.ends\n.end\n"
        );
        for dialect in [
            SpiceDialect::BestAvailable,
            SpiceDialect::Ngspice,
            SpiceDialect::Xyce,
        ] {
            for point in noise(&engine(dialect), &deck, source) {
                relative(point.input_gain_squared, gain);
                assert!(point.input_referred_density > 0.0);
                let out = point
                    .node_names
                    .iter()
                    .position(|n| n.eq_ignore_ascii_case("out"))
                    .unwrap();
                assert!(point.voltages[out].norm() < 1e-12);
            }
        }
    }
}

#[cfg_attr(target_arch = "wasm32", wasm_bindgen_test::wasm_bindgen_test)]
#[cfg_attr(not(target_arch = "wasm32"), test)]
fn current_referral_includes_two_unclamped_input_terminals() {
    let deck = "Floating current input\nIIN ref out DC 0 AC 2m 30\nITRIM 0 out DC 0 AC 0.5m\nR1 out 0 1k\nR2 ref 0 2k\n.end\n";
    for point in noise(&engine(SpiceDialect::BestAvailable), deck, "IIN") {
        // The differential port sees R1+R2, and the two independent thermal
        // voltage spectra add. Both adjoint injection coordinates are nonzero.
        relative(point.input_gain_squared, 9e6);
        relative(
            point.output_noise_density,
            4.0 * 1.380649e-23 * 300.15 * 3e3,
        );
        relative(
            point.input_referred_density,
            4.0 * 1.380649e-23 * 300.15 / 3e3,
        );
    }
}

#[cfg_attr(target_arch = "wasm32", wasm_bindgen_test::wasm_bindgen_test)]
#[cfg_attr(not(target_arch = "wasm32"), test)]
fn explicit_ac_output_referral_keeps_full_differential_ac_response() {
    let deck = "Xyce differential noise\nVIN in ref DC 0 AC 2 30\nVREF ref 0 DC 0 AC 0.3 60\nITRIM out ref DC 0 AC 700u -40\nR1 in out 1k\nC1 out ref 1u\n.end\n";
    let ac_reference = Engine::new(SimulationConfig {
        noise_reference: rspice_core::config::NoiseReference::AcOutput,
        ..SimulationConfig::default()
    });
    for source in ["VIN", "ITRIM"] {
        for point in noise(&ac_reference, deck, source) {
            let index = |name: &str| {
                point
                    .node_names
                    .iter()
                    .position(|n| n.eq_ignore_ascii_case(name))
                    .unwrap()
            };
            let gain = (point.voltages[index("out")] - point.voltages[index("ref")]).norm_sqr();
            relative(point.input_gain_squared, gain);
            relative(
                point.input_referred_density,
                point.output_noise_density / gain,
            );
        }
    }
}

#[cfg_attr(target_arch = "wasm32", wasm_bindgen_test::wasm_bindgen_test)]
#[cfg_attr(not(target_arch = "wasm32"), test)]
fn referral_survives_subnormal_and_rounded_zero_output_power() {
    let engine = Engine::default();
    // Two series resistors ahead of a noiseless buffer have the same
    // input noise at every nonzero gain, even if the output PSD rounds away.
    let expected = 4. * 1.380649e-23 * 300.15 * 1e3;
    for gain in [1e-153, 1e-154, 1e-200] {
        let deck = Netlist::parse(&format!(
            "attenuator\nVIN in 0 0 AC 1\nR1 in m 500\nR2 m a 500\nE1 out 0 a 0 {gain}\n.end\n"
        ))
        .unwrap();
        let frequencies = [1., 2.];
        let detailed = engine
            .run_noise_named_with_input_source_and_abort(
                &deck,
                "out",
                None,
                "VIN",
                &frequencies,
                300.15,
                &NoAbort,
            )
            .unwrap();
        let spectra = engine
            .run_noise_spectra_named_with_input_source_and_abort(
                &deck,
                "out",
                None,
                "VIN",
                &frequencies,
                300.15,
                &NoAbort,
            )
            .unwrap();
        let totals = engine
            .run_noise_totals_named_with_input_source_and_abort(
                &deck,
                "out",
                None,
                "VIN",
                &frequencies,
                300.15,
                &NoAbort,
            )
            .unwrap();
        for points in [&detailed, &spectra, &totals.points] {
            for point in points {
                relative(point.input_gain_magnitude, gain);
                assert!(point.input_referral_available());
                assert!(point.output_noise_density < f64::MIN_POSITIVE);
                relative(point.input_referred_density, expected);
            }
        }
        assert_eq!(detailed[0].contributions.len(), 2);
        for source in &detailed[0].contributions {
            relative(source.input_contribution, expected / 2.);
        }
        relative(totals.spice_band_totals.1, expected.sqrt());
    }
}

#[cfg_attr(target_arch = "wasm32", wasm_bindgen_test::wasm_bindgen_test)]
#[cfg_attr(not(target_arch = "wasm32"), test)]
fn buffered_rc_stopband_preserves_the_input_johnson_noise() {
    use std::fmt::Write;
    let mut deck = String::from("filter\nVIN in 0 0 AC 1\nR1 in x0 1k\n");
    for i in 0..20 {
        let j = i + 1;
        writeln!(
            deck,
            "E{i} y{i} 0 x{i} 0 1\nRf{i} y{i} x{j} 1k noiseless\nC{i} x{j} 0 1u"
        )
        .unwrap();
    }
    deck.push_str(".end\n");
    let frequency = 1e11 / std::f64::consts::TAU;
    let points = Engine::default()
        .run_noise_named_with_input_source_and_abort(
            &Netlist::parse(&deck).unwrap(),
            "x20",
            None,
            "VIN",
            &[frequency],
            300.15,
            &NoAbort,
        )
        .unwrap();
    relative(points[0].input_gain_magnitude, 1e-160);
    assert_eq!(points[0].output_noise_density, 0.);
    relative(
        points[0].input_referred_density,
        4. * 1.380649e-23 * 300.15 * 1e3,
    );
}

#[cfg_attr(target_arch = "wasm32", wasm_bindgen_test::wasm_bindgen_test)]
#[cfg_attr(not(target_arch = "wasm32"), test)]
fn totals_only_noise_keeps_exact_spectra_and_band_with_a_linear_result_budget() {
    let deck = Netlist::parse(
        "varying gain\nIIN 0 in DC 1m AC 2\nR1 in out 1k\nR2 out 0 2k\nC1 out 0 1u\nC2 in 0 10n\n.end\n"
    ).unwrap();
    let frequencies: Vec<_> = (1..=64).map(|x| f64::from(x * x)).collect();
    let run = |engine: &Engine| {
        engine.run_noise_named_with_input_source_and_abort(
            &deck,
            "out",
            None,
            "IIN",
            &frequencies,
            300.15,
            &NoAbort,
        )
    };
    let detailed = run(&engine(SpiceDialect::BestAvailable)).unwrap();
    let band = rspice_core::analysis::IntegratedNoise::from_slice(&detailed);
    let expected = band.spice_band_totals();
    assert!(expected.0 > 0. && expected.1 > 0.);
    let budget = frequencies.len() * 5 + 2;
    let limited = |n| {
        let mut config = SimulationConfig::default();
        config.resource_limits.max_result_values = n;
        Engine::new(config)
    };
    assert!(
        run(&limited(budget))
            .unwrap_err()
            .to_string()
            .contains("result_values")
    );
    let totals = |engine: &Engine| {
        engine.run_noise_totals_named_with_input_source_and_abort(
            &deck,
            "out",
            None,
            "IIN",
            &frequencies,
            300.15,
            &NoAbort,
        )
    };
    for invalid in [[10., 10.], [10., 1.]] {
        let err = limited(budget)
            .run_noise_totals_named_with_input_source_and_abort(
                &deck, "out", None, "IIN", &invalid, 300.15, &NoAbort,
            )
            .unwrap_err();
        assert!(err.to_string().contains("strictly increasing"), "{err}");
    }
    let compact = totals(&limited(budget)).unwrap();
    assert_eq!(compact.spice_band_totals, expected);
    let verify = |points: &[NoiseResult]| {
        let missing =
            rspice_core::analysis::IntegratedNoise::from_slice(points).spice_band_totals();
        assert!(missing.0.is_nan() && missing.1.is_nan());
        assert_eq!(points.len(), detailed.len());
        for (point, full) in points.iter().zip(&detailed) {
            assert_eq!(point.retained_value_count(), 5);
            assert!(point.contribution_catalog.is_empty());
            assert_eq!(point.contributions.capacity(), 0);
            assert!(point.node_names.is_empty() && point.branch_names.is_empty());
            assert_eq!(point.frequency, full.frequency);
            assert_eq!(point.input_quantity, full.input_quantity);
            assert_eq!(point.input_gain_magnitude, full.input_gain_magnitude);
            assert_eq!(point.input_gain_squared, full.input_gain_squared);
            assert_eq!(point.output_noise_density, full.output_noise_density);
            assert_eq!(point.input_referred_density, full.input_referred_density);
        }
    };
    verify(&compact.points);
    let spectra = |workers, limit| {
        let mut config = SimulationConfig::default();
        config.resource_limits.max_parallel_workers = workers;
        config.resource_limits.max_result_values = limit;
        Engine::new(config).run_noise_spectra_named_with_input_source_and_abort(
            &deck,
            "out",
            None,
            "IIN",
            &frequencies,
            300.15,
            &NoAbort,
        )
    };
    let spectrum_budget = frequencies.len() * 5;
    verify(&spectra(1, spectrum_budget).unwrap());
    #[cfg(feature = "parallel")]
    rayon::ThreadPoolBuilder::new()
        .num_threads(4)
        .build()
        .unwrap()
        .install(|| {
            verify(&spectra(4, spectrum_budget).unwrap());
        });
    assert!(
        spectra(1, spectrum_budget - 1)
            .unwrap_err()
            .to_string()
            .contains("result_values")
    );
    assert!(
        totals(&limited(budget - 1))
            .unwrap_err()
            .to_string()
            .contains("result_values")
    );
}

#[cfg_attr(target_arch = "wasm32", wasm_bindgen_test::wasm_bindgen_test)]
#[cfg_attr(not(target_arch = "wasm32"), test)]
fn authored_current_multiplicity_distinguishes_swept_gain_and_total_port_units() {
    let deck = "parallel inputs\nIIN 0 out DC 0 AC 1 30 M=4\nR1 out ref 1k\nVREF ref 0 0\n.end\n";
    let network = Netlist::parse(deck).unwrap();
    let core = Engine::default();
    let dc = core
        .run_transfer_function_with_abort(&network, "out", None, false, "IIN", &NoAbort)
        .unwrap();
    relative(dc.gain, 1000.);
    relative(dc.input_impedance, 1000.);
    relative(dc.output_impedance, 1000.);

    let swept = core
        .run_swept_transfer_function_with_abort(&network, "VREF", None, true, &[1., 1e6], &NoAbort)
        .unwrap();
    let source = swept.sources.iter().find(|c| c.source == "IIN").unwrap();
    for z in &source.transfer {
        relative(z.re, 4.);
        assert!(z.im.abs() < 1e-12);
    }

    let authored_ac = Engine::new(SimulationConfig {
        noise_reference: rspice_core::config::NoiseReference::AcOutput,
        ..SimulationConfig::default()
    });
    for (engine, gain) in [(&core, 1e6), (&authored_ac, 16e6)] {
        for point in noise(engine, deck, "IIN") {
            relative(point.input_gain_squared, gain);
            relative(
                point.input_referred_density,
                point.output_noise_density / gain,
            );
        }
    }
}
