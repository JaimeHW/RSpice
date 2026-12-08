use crate::Value;
use crate::netlist::{ElementKind, Netlist, Prbs};

fn source(deck: &str, path: &str) -> Result<Prbs, String> {
    let netlist = Netlist::parse_with_path(deck, std::path::Path::new(path))
        .map_err(|error| error.to_string())?;
    let prbs = netlist
        .elements
        .iter()
        .find_map(|element| match &element.kind {
            ElementKind::VoltageSource(spec) => spec.prbs().cloned(),
            _ => None,
        });
    Ok(prbs.unwrap_or_else(|| panic!("no bit sequence source in {deck}")))
}

fn spectre(parameters: &str) -> Result<Prbs, String> {
    source(
        &format!(
            "simulator lang=spectre\nv1 (out 0) vsource type=prbs {parameters}\n\
             r1 (out 0) resistor r=1k\n"
        ),
        "prbs.scs",
    )
}

fn hspice(card: &str) -> Prbs {
    source(
        &format!("* lfsr\nV1 out 0 {card}\nR1 out 0 1k\n.end\n"),
        "lfsr.sp",
    )
    .unwrap_or_else(|error| panic!("{card}: {error}"))
}

/// Everything a run reads: bits, edges, levels and slopes.
fn assert_same_waveform(spectre: &Prbs, hspice: &Prbs) {
    assert_eq!(spectre.register_length(), hspice.register_length());
    assert_eq!(spectre.taps(), hspice.taps());
    assert_eq!(spectre.seed(), hspice.seed());
    assert_eq!(spectre.first_bits(600), hspice.first_bits(600));
    assert_eq!(spectre.jitter(), hspice.jitter());
    let (a, b) = (spectre.timing(), hspice.timing());
    assert_eq!((a.delay, a.rise, a.fall), (b.delay, b.rise, b.fall));
    // `period=1n` reaches the card as the rate 1/(1n), whose reciprocal
    // may be an ulp from HSPICE's 1g.
    assert!((a.bit_period - b.bit_period).abs() <= 1e-24, "{a:?} {b:?}");
    for step in 0..20_000 {
        let time = Value::from(step) * 31e-12;
        for left in [false, true] {
            let (value, slope) = spectre.value_and_slope(time, left);
            let (expected, expected_slope) = hspice.value_and_slope(time, left);
            assert!(
                (value - expected).abs() <= 1e-9
                    && (slope - expected_slope).abs() <= 1e-6 * expected_slope.abs().max(1.0),
                "at {time:e} s: ({value}, {slope}) against ({expected}, {expected_slope})"
            );
        }
    }
}

#[test]
fn the_spectre_spelling_plays_the_hspice_waveform() {
    let lowered = spectre(
        "val0=0.5 val1=2.5 period=1n rise=100p fall=250p delay=3n registerlength=7 \
         lfsrseed=[1 3 7] rjrms=2p rjseed=5 pjamp=10p pjfreq=37M pjtype=square",
    )
    .expect("the Spectre source lowers");
    // Stages 1, 3 and 7 of seven start at one: 1010001 in binary.
    let card = hspice(
        "LFSR(0.5 2.5 3n 100p 250p 1g 81 [7, 6]) RJRMS=2p RJSEED=5 PJAMP=10p PJFREQ=37meg \
         PJTYPE=square",
    );
    assert_same_waveform(&lowered, &card);
}

#[test]
fn spectre_defaults_fill_the_edges_and_the_seed() {
    // Rise and fall default to a tenth of the period, the seed to all ones,
    // and a bare register length to its standard taps.
    let lowered = spectre("val0=0 val1=1 period=1n registerlength=7").expect("lowers");
    assert_same_waveform(&lowered, &hspice("LFSR(0 1 0 100p 100p 1g 127 [7, 6])"));
    // A rise alone sets the fall too, and taps carry their own length.
    let lowered =
        spectre("val0=0 val1=1 period=1n rise=40p lfsrtaps=[9 5] lfsrseed=[9]").expect("lowers");
    assert_same_waveform(&lowered, &hspice("LFSR(0 1 0 40p 40p 1g 1 [9, 5])"));
}

#[test]
fn what_a_spectre_prbs_source_refuses() {
    for (parameters, expected) in [
        (
            "val0=0 val1=1 period=1n",
            "needs registerlength= or lfsrtaps= for its type=prbs register",
        ),
        (
            "val0=0 val1=1 period=1n registerlength=7 lfsrtaps=[9 5]",
            "has registerlength=7 but lfsrtaps whose largest tap is 9",
        ),
        (
            "val0=0 val1=1 period=1n registerlength=40",
            "has registerlength=40; a register has 2 to 32 stages",
        ),
        (
            "val0=0 val1=1 period=1n registerlength=7 lfsrseed=[8]",
            "lists stage 8 in lfsrseed, but its register has stages 1 to 7",
        ),
        (
            "val0=0 val1=1 period=1n registerlength=n",
            "writes registerlength=n; it must be written as whole numbers",
        ),
        ("val1=1 period=1n registerlength=7", "requires val0="),
        (
            "val0=0 val1=1 period=1n registerlength=7 edgetype=halfsine",
            "unsupported parameters: edgetype",
        ),
    ] {
        let error = spectre(parameters).expect_err(parameters);
        assert!(error.contains(expected), "{parameters}: {error}");
    }
}
