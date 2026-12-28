//! Exact nonlinear-HB source-constraint orientation pinned against basic
//! circuit physics.
//!
//! The nonlinear Newton path retains ideal voltage sources as MNA branch
//! constraints. Their incidence and authored spectrum must reproduce source
//! polarity: a +2 V rail has to come out at +2 V, and a cosine-phase SIN drive
//! must appear in-phase at the driven node. A mirrored constraint produces an
//! inverted bias that a symmetric-drive rectifier test can never catch.

use rspice_core::analysis::harmonic_balance::{HbConfig, HbTone};
use rspice_core::engine::{Engine, HbAnalysisResult, SimulationConfig};
use rspice_core::netlist::Netlist;

fn run_hb(deck: &str, freq: f64, harmonics: usize) -> HbAnalysisResult {
    let netlist = Netlist::parse(deck).expect("deck parses");
    let engine = Engine::new(SimulationConfig::default());
    let config = HbConfig::new(freq).with_harmonics(harmonics);
    engine.run_hb(&netlist, config).expect("HB completes")
}

fn coefficient(result: &HbAnalysisResult, node: &str, k: usize) -> num_complex::Complex64 {
    result
        .result
        .spectral_voltages
        .iter()
        .find(|sv| sv.node_name.eq_ignore_ascii_case(node))
        .unwrap_or_else(|| panic!("node {node} present"))
        .coefficients[k]
}

#[test]
fn tied_current_terminals_preserve_the_dc_and_harmonic_solution() {
    for terminals in ["out out", "0 0"] {
        let result = run_hb(
            &format!(
                "tied HB current terminals\nI1 0 out SIN(1 2 1meg 0 0 127)\nI2 {terminals} SIN(1e100 1e100 1meg 0 0 127)\nR1 out 0 1\n.end\n"
            ),
            1e6,
            2,
        );
        assert!(result.converged);
        assert!((coefficient(&result, "out", 0).re - 1.0).abs() < 1e-12);
        // Public HB coefficients are physical peak phasors.
        let expected = num_complex::Complex64::from_polar(2.0, 37.0_f64.to_radians());
        let actual = coefficient(&result, "out", 1);
        assert!(
            (actual - expected).norm() < 1e-12,
            "{terminals}: {actual} vs {expected}"
        );
    }
}

#[test]
fn tied_admittance_terminals_preserve_dc_and_harmonic_response() {
    let frequency = 1e6;
    let expected = num_complex::Complex64::new(1.0, 0.0)
        / num_complex::Complex64::new(1.0, std::f64::consts::TAU * frequency * 1e-9);
    for terminals in ["out out", "0 0"] {
        for device in [
            format!("R2 {terminals} 1e-20"),
            format!("C2 {terminals} 1e6"),
            format!("D2 {terminals} dm\n.model dm D(IS=1e20 CJO=1e20)"),
            format!(
                "J2 {terminals} {} jm\n.model jm NJF(BETA=1e20 VTO=-1 IS=1e20 CGS=1e20 CGD=1e20)",
                terminals.split_whitespace().next().unwrap()
            ),
            format!(
                "M2 {terminals} {terminals} mm W=1 L=1\n.model mm NMOS(LEVEL=1 KP=1e20 VTO=-0.73 TOX=1e-30 IS=1e20 CGSO=1e20 CGDO=1e20 CGBO=1e20 CBD=1e20 CBS=1e20)"
            ),
        ] {
            let result = run_hb(
                &format!(
                    "tied HB admittance\nI1 0 out SIN(1 1 1meg 0 0 90)\nR1 out 0 1\nC1 out 0 1n\n{device}\n.end\n"
                ),
                frequency,
                2,
            );
            assert!(result.converged, "{device}");
            assert!(
                (coefficient(&result, "out", 0).re - 1.0).abs() < 1e-12,
                "{device}"
            );
            let actual = coefficient(&result, "out", 1);
            assert!(
                (actual - expected).norm() < 1e-12,
                "{device}: {actual} vs {expected}"
            );
        }
    }
}

#[test]
fn dc_rail_keeps_its_polarity_through_exact_mna_constraint() {
    // Forward-biased diode behind a +2 V rail: V(vin) must sit at +2 V and the
    // diode node at one forward drop, ~0.72 V for Is=1e-14 at ~13 mA.
    let deck = "\
* forward-biased diode behind a dc rail
v1 vin 0 dc 2.0
r1 vin vd 100
d1 vd 0 dmod
c1 vd 0 1n
.model dmod D IS=1e-14 N=1.0
.end
";
    let result = run_hb(deck, 1.0e6, 4);
    assert!(result.converged, "HB must converge");

    let vin_dc = coefficient(&result, "vin", 0).re;
    let vd_dc = coefficient(&result, "vd", 0).re;

    assert!(
        (vin_dc - 2.0).abs() < 0.05,
        "rail node must hold +2 V, got {vin_dc}"
    );
    assert!(
        (0.55..0.85).contains(&vd_dc),
        "diode node must sit one forward drop above ground, got {vd_dc}"
    );
}

#[test]
fn a_sin_drive_is_in_phase_at_the_driven_node() {
    // Small-signal divider with a mostly-off diode: the fundamental at the
    // driven node must match the source phasor, a 10 mV cosine at 0 degrees.
    let deck = "\
* in-phase sin drive check
v1 a 0 sin(0 0.01 1meg 0 0 90)
r1 a b 1k
r2 b 0 1k
d1 b 0 dmod
c1 b 0 1p
.model dmod D IS=1e-14 N=1.0
.end
";
    let result = run_hb(deck, 1.0e6, 4);
    assert!(result.converged, "HB must converge");

    let a_fund = coefficient(&result, "a", 1);
    assert!(
        a_fund.re > 0.004,
        "driven node fundamental must be in phase with the source, got {a_fund}"
    );
    assert!(
        a_fund.im.abs() < 0.002,
        "driven node fundamental must be nearly real, got {a_fund}"
    );
}

#[test]
fn multi_tone_hb_maps_each_tone_to_its_source() {
    // Theory: each source drives its own resistor, so V1 (1 V at F0) appears
    // only at F0 and V2 (2 V at 2 F0) only at its tone, the second harmonic.
    let f0 = 1.0e6;
    let netlist = Netlist::parse(
        "multi-tone sources\nV1 n1 0 SIN(0 1 1meg 0 0 90)\nR1 n1 0 1k\nV2 n2 0 SIN(0 2 2meg 0 0 90)\nR2 n2 0 1k\n.end\n",
    )
    .expect("deck parses");
    let config = HbConfig::multi_tone(vec![
        HbTone::new(f0, 2).with_source("V1"),
        HbTone::new(2.0 * f0, 2).with_source("V2"),
    ]);
    let result = Engine::default()
        .run_hb(&netlist, config)
        .expect("HB completes");
    assert!((result.fundamental_freq - f0).abs() <= 1e-6 * f0);
    assert_eq!(result.num_harmonics, 4);
    for (node, k, expected, tolerance) in [
        ("n1", 1, 1.0, 2e-3),
        ("n1", 2, 0.0, 1e-12),
        ("n2", 1, 0.0, 1e-12),
        ("n2", 2, 2.0, 4e-3),
    ] {
        let magnitude = coefficient(&result, node, k).norm();
        assert!(
            (magnitude - expected).abs() < tolerance,
            "|{node}[{k}]| = {magnitude}, expected {expected}"
        );
    }
}

#[test]
fn an_ac_value_contributes_only_its_dc_to_the_steady_state() {
    // The AC value is the small-signal excitation `.AC`, PAC and the
    // S-parameter sweeps read. Harmonic balance takes its drive from the
    // transient waveform, so these sources hold their bias and nothing else.
    let result = run_hb(
        "ac values at rest\nV1 a 0 DC 0.5 AC 1\nR1 a 0 1k\nI1 0 b DC 1m AC 1m 45\nR2 b 0 1k\nV2 c 0 AC 2\nR3 c 0 1k\n.end\n",
        1e6,
        3,
    );
    assert!(result.converged);
    for (node, dc) in [("a", 0.5), ("b", 1.0), ("c", 0.0)] {
        let bias = coefficient(&result, node, 0);
        assert!(
            (bias.re - dc).abs() < 1e-12 && bias.im == 0.0,
            "{node}: {bias}"
        );
        for k in 1..=3 {
            let harmonic = coefficient(&result, node, k);
            assert!(harmonic.norm() < 1e-15, "{node}[{k}] = {harmonic}");
        }
    }
}

#[test]
fn a_tone_naming_a_source_without_a_waveform_at_its_frequency_is_refused() {
    let f0 = 1.0e6;
    let refusal = |sources: &str| {
        let netlist = Netlist::parse(&format!(
            "named tone\n{sources}R1 n1 0 1k\nR2 n2 0 1k\n.end\n"
        ))
        .expect("deck parses");
        let config = HbConfig::multi_tone(vec![
            HbTone::new(f0, 2).with_source("V1"),
            HbTone::new(2.0 * f0, 2).with_source("V2"),
        ]);
        Engine::default()
            .run_hb(&netlist, config)
            .expect_err("a named source without the tone's waveform is refused")
            .to_string()
    };

    // An AC value is not a tone.
    let message = refusal("V1 n1 0 DC 0 AC 1\nV2 n2 0 SIN(0 2 2meg 0 0 90)\n");
    assert!(
        message.contains("V1 has no waveform at 1 MHz")
            && message.contains("give V1 a SIN at 1 MHz"),
        "{message}"
    );

    // Nor is a waveform at another of the basis frequencies.
    let message = refusal("V1 n1 0 SIN(0 1 1meg 0 0 90)\nV2 n2 0 SIN(0 2 1meg 0 0 90)\n");
    assert!(message.contains("give V2 a SIN at 2 MHz"), "{message}");
}

#[test]
fn devices_see_the_physical_voltage_swing() {
    // Diode clipper driven at 0.45 V amplitude: the diode barely conducts
    // (peak current ~0.4 uA into 1k), so the DC shift and second harmonic at
    // the diode node must be sub-millivolt. Before the amplitude-to-Fourier-
    // coefficient boundary conversion, devices were evaluated at twice the
    // drive (an effective 0.9 V swing), which clips hard and parks tens of
    // millivolts of DC and HD2 here.
    let deck = "\
* clipper swing pin (conduction only: junction charge pinned off so this
* test isolates the amplitude convention through the exponential)
v1 in 0 sin(0 0.45 1meg)
r1 in d 1k
d1 d 0 dmod
c1 d 0 1p
.model dmod D IS=1e-14 N=1.0 CJ0=0 TT=0
.end
";
    let result = run_hb(deck, 1.0e6, 8);
    assert!(result.converged, "HB must converge");

    let dc = coefficient(&result, "d", 0).re;
    let h1 = coefficient(&result, "d", 1);
    let h2 = coefficient(&result, "d", 2).norm();

    assert!(
        dc.abs() < 2e-3,
        "a 0.45 V drive must not rectify visibly at the diode node: dc = {dc:.6}"
    );
    assert!(
        (h1.norm() - 0.45).abs() < 0.01 * 0.45,
        "fundamental must pass at the physical amplitude: |h1| = {:.6}",
        h1.norm()
    );
    assert!(
        h2 < 2e-3,
        "second harmonic must be sub-millivolt at this drive: |h2| = {h2:.6}"
    );
}

#[test]
fn rshunt_is_present_in_the_harmonic_balance_conductance_operator() {
    let deck = "\
* RSHUNT-only HB transfer
i1 0 out sin(0 1m 1meg)
.options rshunt=1k
    .end
";
    let result = run_hb(deck, 1.0e6, 4);
    let fundamental = coefficient(&result, "out", 1);
    assert!(
        result.converged,
        "HB must converge; computed fundamental was {fundamental}"
    );
    assert!(
        (fundamental.norm() - 1.0).abs() <= 1.0e-6,
        "1 mA through the 1 kOhm RSHUNT must produce a 1 V peak, got {fundamental}"
    );
}

#[test]
fn high_impedance_linear_hb_response_is_not_discarded_as_a_tiny_pivot() {
    let deck = "\
* 1 A through 1 EOhm is a valid, deliberately scaled HB problem
i1 0 out sin(0 1 1meg)
r1 out 0 1e18
.end
";
    let result = run_hb(deck, 1.0e6, 2);
    let fundamental = coefficient(&result, "out", 1);

    assert!(result.converged, "high-impedance HB solve must converge");
    assert!(
        (fundamental.norm() - 1.0e18).abs() <= 1.0e3,
        "1 A through 1 EOhm must produce a 1e18 V amplitude, got {fundamental}"
    );
}

#[test]
fn subpicovolt_hb_drive_is_not_reclassified_as_zero() {
    let deck = "\
* exact source topology must be invariant under physical scaling
v1 in 0 sin(0 1e-15 1meg)
r1 in out 1k
r2 out 0 1k
.end
";
    let result = run_hb(deck, 1.0e6, 2);
    let input = coefficient(&result, "in", 1);
    let output = coefficient(&result, "out", 1);

    assert!(input.norm() > 0.0, "the authored 1 fV drive was erased");
    assert!(
        (output / input - num_complex::Complex64::new(0.5, 0.0)).norm() < 1.0e-12,
        "scaled divider transfer changed: input={input}, output={output}"
    );
}

#[test]
fn distortion_metadata_preserves_the_wrapped_hb_waveform() {
    let bare = run_hb(
        "wrapped-source reference\n\
         v1 out 0 sin(0.25 0.1 1meg)\n\
         r1 out 0 1k\n\
         .end\n",
        1.0e6,
        2,
    );
    let wrapped = run_hb(
        "wrapped distortion source\n\
         v1 out 0 sin(0.25 0.1 1meg) distof1 2m 30\n\
         r1 out 0 1k\n\
         .end\n",
        1.0e6,
        2,
    );

    for harmonic in 0..=2 {
        assert_eq!(
            coefficient(&wrapped, "out", harmonic),
            coefficient(&bare, "out", harmonic),
            "DISTOF metadata changed HB harmonic {harmonic}"
        );
    }
}

#[test]
fn unsupported_time_waveforms_fail_instead_of_becoming_dc() {
    for (source, waveform, expected) in [
        ("v1", "exp(0 1 1n 1n 2n 1n)", "EXP is not periodic"),
        ("v1", "pwl(0 0 1u 1 2u 0) r=0", "periodic PWL"),
        ("v1", "trnoise(1m 1n 0 0)", "TRNOISE is stochastic"),
        ("i1", "trrandom(2 1u 2u 3 4)", "TRRANDOM is stochastic"),
    ] {
        let deck =
            format!("unsupported HB waveform\n{source} out 0 {waveform}\nr1 out 0 1k\n.end\n");
        let netlist = Netlist::parse(&deck).expect("unsupported waveform deck parses");
        let error = match Engine::new(SimulationConfig::default())
            .run_hb(&netlist, HbConfig::new(1.0e6).with_harmonics(2))
        {
            Ok(_) => panic!("unsupported HB waveform {waveform} must not silently become DC"),
            Err(error) => error,
        };
        assert!(
            error.to_string().contains(expected),
            "unexpected waveform error for {waveform}: {error}"
        );
    }
}

/// No element connects f1 and f2 to ground, so f2, the negative node of their
/// source, is their reference.
#[test]
fn a_linear_part_nothing_connects_to_ground_is_solved_from_its_own_reference() {
    let deck = "\
* The driven part is grounded; f1-f2 is a part of its own.
v1 driven 0 ac 1
r1 driven 0 1k
v2 f1 f2 sin(1 0.5 1meg)
r2 f1 f2 1k
.end
";
    let netlist = Netlist::parse(deck).expect("deck parses");
    let result = Engine::new(SimulationConfig::default())
        .run_hb(&netlist, HbConfig::new(1.0e6).with_harmonics(2))
        .expect("the part has one of its nodes as reference");
    assert!((coefficient(&result, "f1", 0) - 1.0).norm() < 1e-12);
    assert!((coefficient(&result, "f1", 1).norm() - 0.5).abs() < 1e-12);
    for harmonic in 0..=2 {
        assert!(coefficient(&result, "f2", harmonic).norm() < 1e-12);
    }
}

/// Where `x` is sensed to drive itself, nothing says what it is.
#[test]
fn a_linear_hb_system_without_a_unique_solution_is_reported_as_singular() {
    let deck = "\
* e1 holds V(x) at V(x).
v1 driven 0 ac 1
r1 driven 0 1k
e1 x 0 x 0 1
rx x 0 1k
.end
";
    let netlist = Netlist::parse(deck).expect("deck parses");
    let error = Engine::new(SimulationConfig::default())
        .run_hb(&netlist, HbConfig::new(1.0e6).with_harmonics(2))
        .expect_err("a system without a unique solution must fail closed");

    assert!(
        error.to_string().to_ascii_lowercase().contains("singular"),
        "HB must surface the singular solve instead of publishing zeros: {error}"
    );
}

#[test]
fn nonlinear_hb_is_certified_without_a_final_gmin_shunt() {
    let deck = "\
* Reverse-biased weak diode selects nonlinear HB; only its GMIN loads the node.
i1 0 out dc 1p
r1 out 0 1e12
d1 0 out dweak
.model dweak d is=1e-30 n=1 cj0=0 tt=0
.end
";
    let netlist = Netlist::parse(deck).expect("deck parses");
    let mut config = HbConfig::new(1.0e6).with_harmonics(2);
    config.tolerance = 1.0e-9;
    config.abstol = 1.0e-21;
    let result = Engine::new(SimulationConfig::default())
        .run_hb(&netlist, config)
        .expect("nonlinear high-impedance HB converges");
    let dc = coefficient(&result, "out", 0);

    // 1 pA into 1 TOhm beside the diode's junction GMIN of 1e-12 S, the
    // operating point's own law: any continuation shunt left in place would
    // pull the node below 0.5 V.
    assert!(result.converged);
    assert!(
        (dc.re - 0.5).abs() <= 1.0e-6,
        "1 pA through 1 TOhm and 1e-12 S must be 0.5 V after nonlinear HB, got {dc}"
    );
    assert_eq!(dc.im, 0.0);
}
