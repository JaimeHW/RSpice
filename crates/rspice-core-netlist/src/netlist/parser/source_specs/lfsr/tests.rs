use crate::Value;
use crate::netlist::expr::ParamContext;
use crate::netlist::{ElementKind, Netlist, PrbsJitterShape, SourceSpec, parse_source_spec_text};

fn parse(raw: &str) -> Result<SourceSpec, String> {
    parse_source_spec_text(raw, 7, &ParamContext::new()).map_err(|error| error.to_string())
}

fn bits(spec: &SourceSpec, count: usize) -> String {
    spec.prbs()
        .expect("a bit sequence")
        .first_bits(count)
        .into_iter()
        .map(|bit| if bit { '1' } else { '0' })
        .collect()
}

fn close(a: Value, b: Value) -> bool {
    (a - b).abs() <= 1e-12 * b.abs()
}

/// HSPICE User Guide, LFSR Example 1, less its output resistance.
#[test]
fn the_hspice_guides_first_example_plays_its_published_sequence() {
    let spec = parse("LFSR (0 1 0 1n 1n 10meg 3 [2, 5])").expect("the card parses");
    assert_eq!(bits(&spec, 16), "1100011111001101");
    let prbs = spec.prbs().expect("a bit sequence");
    assert_eq!((prbs.low, prbs.high), (0.0, 1.0));
    assert_eq!(prbs.register_length(), 5);
    assert_eq!(prbs.taps(), [5, 2]);
    assert_eq!(prbs.seed(), 3);
    let timing = prbs.timing();
    assert_eq!(timing.delay, 0.0);
    assert!(close(timing.rise, 1e-9) && close(timing.fall, 1e-9));
    assert!(close(timing.bit_period, 1e-7), "{}", timing.bit_period);
    // Without parentheses, as the guide's `[(]` allows.
    let bare = parse("LFSR 0 1 0 1n 1n 10meg 3 [2, 5]").expect("the bare card parses");
    assert_eq!(bits(&bare, 40), bits(&spec, 40));
}

/// HSPICE User Guide, LFSR Example 2: parameters in value positions.
#[test]
fn the_hspice_guides_second_example_reads_its_parameters() {
    let deck = "* lfsr\n\
                .PARAM td1=2.5m tr1=2n\n\
                vin 1 0 LFSR (2 4 td1 tr1 1n 6meg 2 [10, 5, 3, 2])\n\
                R1 1 0 1k\n\
                .end\n";
    let netlist = Netlist::parse(deck).expect("the deck parses");
    let kind = netlist
        .elements
        .iter()
        .find(|element| element.name.eq_ignore_ascii_case("vin"))
        .map(|element| &element.kind);
    let Some(ElementKind::VoltageSource(spec)) = kind else {
        panic!("expected a voltage source, got {kind:?}");
    };
    let prbs = spec.prbs().expect("a bit sequence");
    assert_eq!((prbs.low, prbs.high), (2.0, 4.0));
    let timing = prbs.timing();
    assert!(close(timing.delay, 2.5e-3) && close(timing.rise, 2e-9));
    assert!(close(timing.fall, 1e-9) && close(timing.bit_period, 1.0 / 6e6));
    assert_eq!(prbs.taps(), [10, 5, 3, 2]);
    assert_eq!(prbs.seed(), 2);
}

#[test]
fn jitter_is_written_by_name_inside_or_after_the_parentheses() {
    let inside = parse(
        "LFSR(0 1 0 10p 10p 10g 1 [7, 6] RJRMS=1p RJSEED=9 PJAMP=[2p, 3p] \
         PJFREQ=[1meg, 5meg] PJTYPE=sawtooth)",
    )
    .expect("jitter inside the parentheses parses");
    let after = parse(
        "LFSR(0 1 0 10p 10p 10g 1 [7, 6]) RJRMS=1p RJSEED=9 PJAMP=[2p 3p] \
         PJFREQ=[1meg 5meg] PJTYPE=sawtooth",
    )
    .expect("jitter after the parentheses parses");
    for spec in [&inside, &after] {
        let jitter = spec.prbs().expect("a bit sequence").jitter();
        assert!(close(jitter.random_rms, 1e-12));
        assert_eq!(jitter.random_seed, 9);
        assert_eq!(jitter.tones.len(), 2);
        assert!(close(jitter.tones[0].amplitude, 2e-12) && close(jitter.tones[0].frequency, 1e6));
        assert!(close(jitter.tones[1].amplitude, 3e-12) && close(jitter.tones[1].frequency, 5e6));
        assert_eq!(jitter.shape, PrbsJitterShape::Sawtooth);
    }
    let single =
        parse("LFSR(0 1 0 10p 10p 10g 1 [7, 6] PJAMP=2p PJFREQ=1meg)").expect("one tone parses");
    let jitter = single.prbs().expect("a bit sequence").jitter();
    assert_eq!(jitter.tones.len(), 1);
    assert_eq!(jitter.shape, PrbsJitterShape::Sine);
    assert_eq!(jitter.random_rms, 0.0);
}

#[test]
fn what_an_lfsr_card_refuses() {
    for (card, expected) in [
        (
            "LFSR(0 1 0 1n 1n 10meg 3 [2, 5] rout=10)",
            "LFSR ROUT=10 is not supported; put a resistor of that value in series with the \
             source",
        ),
        (
            "LFSR(0 1 0 1n 1n 10meg 3 [2, 5] ENCODE=DW8b10b)",
            "LFSR ENCODE is for 8b/10b coding, which is not supported",
        ),
        (
            "LFSR(0 1 0 1n 1n 10meg 3)",
            "This LFSR source needs its feedback taps, for example [7, 6]",
        ),
        (
            "LFSR(0 1 0 1n 1n 10meg 0 [2, 5])",
            "This LFSR source has seed 0, which loads an all-zero 5-stage register",
        ),
        (
            "LFSR(0 1 0 1n 1n 10meg 2.5 [2, 5])",
            "LFSR SEED must be a whole number, got 2.5",
        ),
        (
            "LFSR(0 1 0 1n 1n 0 3 [2, 5])",
            "LFSR RATE is the bit rate and must be positive, got 0",
        ),
        (
            "LFSR(0 1 0 1n 1n 10meg 3 [2, 33])",
            "has a largest tap of 33",
        ),
        (
            "LFSR(0 1 0 1n 1n 10meg 3 [2.5, 5])",
            "LFSR taps must be whole numbers",
        ),
        (
            "LFSR(0 1 0 1n 1n 10meg 3 [2, 5] PJAMP=1p)",
            "LFSR PJAMP needs PJFREQ, the frequency of the periodic jitter",
        ),
        (
            "LFSR(0 1 0 1n 1n 10meg 3 [2, 5] PJAMP=[1p 2p] PJFREQ=1meg)",
            "LFSR PJAMP gives 2 values but PJFREQ gives 1; give one frequency for each amplitude",
        ),
        (
            "LFSR(0 1 0 1n 1n 10meg 3 [2, 5] PJTYPE=triangle)",
            "LFSR PJTYPE must be sine, square or sawtooth, got triangle",
        ),
        (
            "LFSR(0 1 0 1n 1n 10meg)",
            "LFSR requires VLOW, VHIGH, TDELAY, TRISE, TFALL, RATE and SEED, but the card \
             gives only 6 values",
        ),
        (
            "LFSR(0 1 0 1n 1n 10meg 3 [2, 5] PJAMP=0.2u PJFREQ=100meg)",
            "has periodic jitter that can move an edge",
        ),
        (
            "LFSR(0 1 0 0 1n 10meg 3 [2, 5])",
            "has a rise time of 0 s, which must be positive",
        ),
        (
            "LFSR(0 1 0 1n 1n 10meg 3 [2, 5] RJRMS=-1p)",
            "has random jitter RJRMS=",
        ),
        (
            "LFSR(0 1 0 1n 1n 10meg 3 [2, 5] BOGUS=1)",
            "Unsupported LFSR option 'BOGUS'",
        ),
    ] {
        // A card's words reach the parser in capitals.
        let error = parse(card).expect_err(card).to_ascii_lowercase();
        assert!(
            error.contains(&expected.to_ascii_lowercase()),
            "{card}: {error}"
        );
    }
}
