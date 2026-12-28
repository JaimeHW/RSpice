//! `.ac` where some currents lie far below the roundings of their neighbours.

use rspice_core::{Complex64, Engine, Netlist};

/// Unity-gain inverting stages. Each amplifier's quiet input `n` sits behind
/// switches that are off, whose currents are near 1e-26 A in a circuit whose
/// other currents are near 1e-4 A.
fn stages(count: usize) -> Netlist {
    let mut deck = "* quiet inputs
VP vp 0 15
V1 o0 0 AC 1
.model off SW(Ron=10 Roff=1T Vt=1 Vh=0.1)
.model leak SW(Ron=10 Roff=1G Vt=1 Vh=0.1)
"
    .to_string();
    for k in 1..=count {
        let previous = k - 1;
        deck.push_str(&format!(
            "Ra{k} o{previous} x{k} 10k
Rf{k} x{k} o{k} 10k
Rn{k} n{k} 0 230
Rx{k} x{k} e{k} 220
Sp{k} vp n{k} 0 vp off
Sv{k} e{k} n{k} 0 vp leak
Cn{k} n{k} e{k} 8p
Rc{k} n{k} m{k} 1T
Eb{k} b{k} n{k} z{k} 0 1
Rz{k} z{k} 0 900
Rb{k} b{k} 0 1T
Em{k} d{k} 0 vp 0 0.5
Rm{k} d{k} m{k} 1m
Rl{k} m{k} vp 12k
G{k} m{k} g{k} b{k} e{k} 1.1m
Rg{k} g{k} m{k} 10G
Eo{k} h{k} m{k} g{k} m{k} 1
Ro{k} h{k} o{k} 52
"
        ));
    }
    Netlist::parse(&(deck + ".end\n")).expect("deck parses")
}

fn voltage(netlist: &Netlist, node: &str, frequency: f64) -> Complex64 {
    let point = Engine::default()
        .run_ac(netlist, &[frequency])
        .unwrap_or_else(|error| panic!("V({node}) at {frequency} Hz: {error}"))
        .remove(0);
    let index = point
        .node_names
        .iter()
        .position(|name| name.eq_ignore_ascii_case(node))
        .expect("node");
    point.voltages[index]
}

/// LTspice 26 gives the values, for five stages.
#[cfg_attr(target_arch = "wasm32", wasm_bindgen_test::wasm_bindgen_test)]
#[cfg_attr(not(target_arch = "wasm32"), test)]
fn currents_below_the_roundings_of_their_neighbours_solve() {
    let five = stages(5);
    for (frequency, quiet) in [
        (1.0, Complex64::new(9.1381764682e-08, 1.0564469702e-15)),
        (10.0, Complex64::new(9.1381764904e-08, 1.0564470260e-14)),
        (50.0, Complex64::new(9.1381764460e-08, 5.2822343499e-14)),
        (1e3, Complex64::new(9.1381764460e-08, 1.0564469852e-12)),
    ] {
        let output = voltage(&five, "o5", frequency);
        let expected = Complex64::new(-0.9999990823953345, 2.51373425e-13 * frequency);
        assert!(
            (output - expected).norm() < 1e-13,
            "{frequency} Hz: {output}"
        );
        let input = voltage(&five, "e5", frequency);
        assert!(
            (input - quiet).norm() < 1e-7 * quiet.norm(),
            "{frequency} Hz: {input}"
        );
    }
    // How far a correction reaches depends on the order of elimination, which
    // changes with the number of stages. The first stage does not.
    for count in 4..=12 {
        let first = voltage(&stages(count), "o1", 10.0);
        let expected = Complex64::new(-0.9999998162899042, 5.0326524e-13);
        assert!((first - expected).norm() < 1e-13, "{count} stages: {first}");
    }
}

#[cfg_attr(target_arch = "wasm32", wasm_bindgen_test::wasm_bindgen_test)]
#[cfg_attr(not(target_arch = "wasm32"), test)]
fn exact_quadrature_sources_preserve_a_femtoampere() {
    for (a, b) in [(-90, 90), (90, 270), (0, 180)] {
        let deck = Netlist::parse(&format!(
            "* AC cancellation\nI1 0 y AC 1 {a}\nI2 0 y AC 1 {b}\nI3 0 y AC 1e-15\nRy y 0 1T\n.end"
        ))
        .unwrap();
        assert!((voltage(&deck, "y", 1e3) - 1e-3).norm() < 1e-16);
    }
    let drive = |phase: &str| {
        let deck =
            Netlist::parse(&format!("* phase\nV1 y 0 AC 1 {phase}\nRy y 0 1k\n.end")).unwrap();
        voltage(&deck, "y", 1e3)
    };
    assert_eq!(drive("3600000000000000000"), Complex64::new(1., 0.));
    assert!(drive("89.99999999999999").re > 0.);
    assert!(drive("90.00000000000001").re < 0.);
}

#[cfg_attr(target_arch = "wasm32", wasm_bindgen_test::wasm_bindgen_test)]
#[cfg_attr(not(target_arch = "wasm32"), test)]
fn a_half_wave_line_inverts_even_between_high_impedances() {
    // Exactly 2^-30 seconds and 2^29 Hz, so the propagation factor is -1.
    let deck = Netlist::parse(
        "* half wave\nV1 in 0 AC 1\nR1 in a 1e15\nT1 a 0 y 0 Z0=1 TD=9.313225746154785e-10\nRy y 0 1e15\n.end",
    ).unwrap();
    let f = 536_870_912.0_f64;
    assert!((voltage(&deck, "y", f) + 0.5).norm() < 1e-12);
    assert!(voltage(&deck, "y", f.next_down()).im < 0.);
    assert!(voltage(&deck, "y", f.next_up()).im > 0.);
}
