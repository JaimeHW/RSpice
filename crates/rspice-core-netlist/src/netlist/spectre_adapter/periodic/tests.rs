use std::path::Path;

use crate::netlist::{AnalysisCommand, Netlist};

// `AnalysisCommand` has no equality of its own; every card it holds prints
// each field it carries, so two that print alike are the same card.

/// The circuit every statement below is read against: one sine drive that
/// names its fundamental and carries the periodic small-signal drive, and a
/// second source that does neither.
const CIRCUIT: &str = "simulator lang=spectre\n\
    VRF (in 0) vsource type=sine ampl=0.1 freq=1M fundname=\"frf\" pacmag=1\n\
    VDD (vdd 0) vsource dc=1\n\
    R1 (in out) resistor r=1k\n\
    C1 (out 0) capacitor c=1n\n";

/// The same circuit in SPICE, named as the Spectre one lowers.
const DOT_CIRCUIT: &str = "dot spelling\n\
    VVRF in 0 SIN(0 0.1 1Meg)\n\
    VVDD vdd 0 DC 1\n\
    R1 in out 1k\n\
    C1 out 0 1n\n";

fn spectre(circuit: &str, statements: &str) -> Result<Netlist, String> {
    Netlist::parse_with_path(
        &format!("{circuit}{statements}\n"),
        Path::new("periodic.scs"),
    )
    .map_err(|error| error.to_string())
}

fn analyses(statements: &str) -> Vec<AnalysisCommand> {
    spectre(CIRCUIT, statements)
        .unwrap_or_else(|error| panic!("{statements}: {error}"))
        .analyses
}

fn dot_analyses(cards: &str) -> Vec<AnalysisCommand> {
    Netlist::parse(&format!("{DOT_CIRCUIT}{cards}\n.end\n"))
        .unwrap_or_else(|error| panic!("{cards}: {error}"))
        .analyses
}

fn refusal(circuit: &str, statements: &str) -> String {
    spectre(circuit, statements)
        .err()
        .unwrap_or_else(|| panic!("{statements} must be refused"))
}

#[test]
fn each_periodic_statement_reads_as_the_card_its_dot_spelling_writes() {
    for (statements, cards) in [
        // A driven steady state, at a frequency or at an exact period.
        ("pss1 pss fund=1M harms=5", ".PSS FUND=1Meg HARMS=5"),
        ("pss1 pss period=1u tstab=2u", ".PSS FUND={1/(1u)} TSTAB=2u"),
        // An oscillator, whose period is a seed and whose node detects it.
        ("pss1 (out 0) pss fund=1M", ".PSS FUND=1Meg OSCNODE=out"),
        (
            "pss1 (out) pss period=1u",
            ".PSS PERIODGUESS=1u OSCNODE=out",
        ),
        // A tone named by its source's fundname=, or given as a frequency.
        ("hb1 hb funds=[\"frf\"]", ".HB 1Meg HARMS=10 SOURCE1=VVRF"),
        ("hb1 hb fundfreqs=[(1M)] maxharms=[8]", ".HB 1Meg HARMS=8"),
        (
            "hb1 hb funds=[\"frf\"] fundfreqs=[1M] maxharms=[6] annotate=status",
            ".HB 1Meg HARMS=6 SOURCE1=VVRF",
        ),
        // The drive is the source carrying pacmag=; every node is reported.
        (
            "pss1 pss fund=1M\npac1 pac start=1k stop=100k dec=5",
            ".PSS FUND=1Meg\n\
             .PAC DEC 5 1k 100k INPUT=VVRF PACMAG=1 MAXSIDEBAND=7 FROM=PSS",
        ),
        // Spectre's lin= counts steps, and SPICE's LIN counts points, one
        // more.
        (
            "pss1 pss fund=1M\n\
             pac1 pac start=1k stop=100k lin=5 sweeptype=relative relharmnum=2 maxsideband=3",
            ".PSS FUND=1Meg\n\
             .PAC LIN 6 1k 100k INPUT=VVRF PACMAG=1 MAXSIDEBAND=3 SWEEPTYPE=RELATIVE \
             RELHARMNUM=2 FROM=PSS",
        ),
        (
            "parameters steps=4\npss1 pss fund=1M\npac1 pac start=1k stop=5k lin=steps",
            ".param steps=4\n\
             .PSS FUND=1Meg\n\
             .PAC LIN 5 1k 5k INPUT=VVRF PACMAG=1 MAXSIDEBAND=7 FROM=PSS",
        ),
        // An hbac reports as many sidebands as its hb keeps harmonics, and
        // no more when it asks for more; the hb keeps twice those harmonics,
        // which RSpice reads the sidebands off.
        (
            "hb1 hb funds=[\"frf\"] maxharms=[8]\nhbac1 hbac start=1k stop=100k dec=5",
            ".HB 1Meg HARMS=16 SOURCE1=VVRF\n\
             .PAC DEC 5 1k 100k INPUT=VVRF PACMAG=1 MAXSIDEBAND=8 FROM=HB",
        ),
        (
            "hb1 hb funds=[\"frf\"] maxharms=[6]\n\
             hbac1 hbac start=1k stop=100k dec=5 maxsideband=9",
            ".HB 1Meg HARMS=12 SOURCE1=VVRF\n\
             .PAC DEC 5 1k 100k INPUT=VVRF PACMAG=1 MAXSIDEBAND=6 FROM=HB",
        ),
        (
            "hb1 hb funds=[\"frf\"]\n\
             hbac1 hbac start=1k stop=100k dec=5 sweeptype=relative relharmvec=[1] \
             maxsideband=4",
            ".HB 1Meg HARMS=10 SOURCE1=VVRF\n\
             .PAC DEC 5 1k 100k INPUT=VVRF PACMAG=1 MAXSIDEBAND=4 SWEEPTYPE=RELATIVE \
             RELHARMNUM=1 FROM=HB",
        ),
        // Noise at a node or a node pair, referred to a source, or offset
        // from a harmonic.
        (
            "pss1 pss fund=1M\npn1 (out 0) pnoise start=1k stop=100k dec=5",
            ".PSS FUND=1Meg\n\
             .PNOISE DEC 5 1k 100k OUT=V(out) MAXSIDEBAND=7 FROM=PSS",
        ),
        (
            "pss1 pss fund=1M\n\
             pn1 (out) pnoise start=1k stop=100k dec=5 iprobe=VRF refsideband=0 maxsideband=3 \
             noisetype=timeaverage",
            ".PSS FUND=1Meg\n\
             .PNOISE DEC 5 1k 100k OUT=V(out) MAXSIDEBAND=3 INPUT=VVRF INPUTSIDEBAND=0 \
             FROM=PSS",
        ),
        (
            "pss1 pss fund=1M\n\
             pn1 (out vdd) pnoise start=1k stop=100k dec=5 sweeptype=relative relharmnum=1",
            ".PSS FUND=1Meg\n\
             .PNOISE DEC 5 1k 100k OUT=V(out,vdd) MAXSIDEBAND=7 OUTSIDEBAND=1 FROM=PSS",
        ),
        // Spectre counts the input sideband from the output frequency, and
        // .PNOISE counts it from the swept offset.
        (
            "pss1 pss fund=1M\n\
             pn1 (out 0) pnoise start=1k stop=100k dec=5 sweeptype=relative relharmnum=1 \
             iprobe=VRF refsideband=-1",
            ".PSS FUND=1Meg\n\
             .PNOISE DEC 5 1k 100k OUT=V(out) MAXSIDEBAND=7 INPUT=VVRF INPUTSIDEBAND=0 \
             OUTSIDEBAND=1 FROM=PSS",
        ),
        // Unsaid, the input sideband is the output's: an amplifier's input
        // is at the frequency its output is read at.
        (
            "pss1 pss fund=1M\n\
             pn1 (out 0) pnoise start=1k stop=100k dec=5 sweeptype=relative relharmnum=1 \
             iprobe=VRF refsidebandoption=individual noiseout=[usb]",
            ".PSS FUND=1Meg\n\
             .PNOISE DEC 5 1k 100k OUT=V(out) MAXSIDEBAND=7 INPUT=VVRF INPUTSIDEBAND=1 \
             OUTSIDEBAND=1 FROM=PSS",
        ),
        // Around an oscillator Spectre sweeps relative to the first harmonic
        // when it is not told; RSpice reads an oscillator's noise there.
        (
            "pss1 (out 0) pss fund=1M\npac1 pac start=1k stop=100k dec=5",
            ".PSS FUND=1Meg OSCNODE=out\n\
             .PAC DEC 5 1k 100k INPUT=VVRF PACMAG=1 MAXSIDEBAND=7 SWEEPTYPE=RELATIVE \
             RELHARMNUM=1 FROM=PSS",
        ),
        (
            "pss1 (out 0) pss fund=1M\npn1 (out 0) pnoise start=1k stop=100k dec=5",
            ".PSS FUND=1Meg OSCNODE=out\n\
             .PNOISE DEC 5 1k 100k OUT=V(out) MAXSIDEBAND=7 FROM=PSS",
        ),
        (
            "pss1 (out 0) pss fund=1M\n\
             pn1 (out 0) pnoise start=1k stop=100k dec=5 sweeptype=relative relharmnum=1",
            ".PSS FUND=1Meg OSCNODE=out\n\
             .PNOISE DEC 5 1k 100k OUT=V(out) MAXSIDEBAND=7 FROM=PSS",
        ),
        // Phase noise puts the same noise on both sidebands of a harmonic.
        (
            "pss1 (out 0) pss fund=1M\n\
             pn1 (out 0) pnoise start=1k stop=100k dec=5 noiseout=[pm lsb]",
            ".PSS FUND=1Meg OSCNODE=out\n\
             .PNOISE DEC 5 1k 100k OUT=V(out) MAXSIDEBAND=7 FROM=PSS",
        ),
        (
            "hb1 hb funds=[\"frf\"] maxharms=[6]\n\
             hn1 (out 0) hbnoise start=1k stop=100k dec=5 iprobe=VRF refsideband=[0]",
            ".HB 1Meg HARMS=12 SOURCE1=VVRF\n\
             .PNOISE DEC 5 1k 100k OUT=V(out) MAXSIDEBAND=6 INPUT=VVRF INPUTSIDEBAND=0 \
             FROM=HB",
        ),
        // Every source's transfer into one output, at each input sideband
        // the hb keeps harmonics for.
        (
            "hb1 hb funds=[\"frf\"] maxharms=[6]\nhx1 (out 0) hbxf start=1k stop=100k dec=5",
            ".HB 1Meg HARMS=12 SOURCE1=VVRF\n\
             .PXF DEC 5 1k 100k OUT=V(out) SOURCES=ALL MAXSIDEBAND=6 FROM=HB",
        ),
        (
            "hb1 hb funds=[\"frf\"] maxharms=[6]\n\
             hx1 (out vdd) hbxf start=1k stop=100k dec=5 sidevec=[1 -1 0] stimuli=sources",
            ".HB 1Meg HARMS=6 SOURCE1=VVRF\n\
             .PXF DEC 5 1k 100k OUT=V(out,vdd) SOURCES=ALL SIDEBANDS=(1,-1,0) FROM=HB",
        ),
        (
            "hb1 hb funds=[\"frf\"]\n\
             hx1 hbxf start=1k stop=100k dec=5 probe=VDD maxsideband=2 sweeptype=relative \
             relharmvec=[1] freqaxis=out",
            ".HB 1Meg HARMS=10 SOURCE1=VVRF\n\
             .PXF DEC 5 1k 100k OUT=I(VVDD) SOURCES=ALL MAXSIDEBAND=2 SWEEPTYPE=RELATIVE \
             RELHARMNUM=1 FREQAXIS=OUT FROM=HB",
        ),
        (
            "hb1 hb funds=[\"frf\"] maxharms=[3]\n\
             hx1 (out 0) hbxf start=1k stop=100k dec=5 maxsideband=7 freqaxis=absin",
            ".HB 1Meg HARMS=6 SOURCE1=VVRF\n\
             .PXF DEC 5 1k 100k OUT=V(out) SOURCES=ALL MAXSIDEBAND=3 FROM=HB",
        ),
        // Around a pss, sidebands -7 to 7 unless told, and relative to the
        // first harmonic around an oscillator.
        (
            "pss1 pss fund=1M\npx1 (out 0) pxf start=1k stop=100k dec=5",
            ".PSS FUND=1Meg\n\
             .PXF DEC 5 1k 100k OUT=V(out) SOURCES=ALL MAXSIDEBAND=7 FROM=PSS",
        ),
        (
            "pss1 pss fund=1M\n\
             px1 pxf start=1k stop=100k dec=5 probe=VDD maxsideband=3 freqaxis=out \
             stimuli=sources",
            ".PSS FUND=1Meg\n\
             .PXF DEC 5 1k 100k OUT=I(VVDD) SOURCES=ALL MAXSIDEBAND=3 FREQAXIS=OUT FROM=PSS",
        ),
        (
            "pss1 (out 0) pss fund=1M\npx1 (out 0) pxf start=1k stop=100k dec=5 sidevec=[1 -1]",
            ".PSS FUND=1Meg OSCNODE=out\n\
             .PXF DEC 5 1k 100k OUT=V(out) SOURCES=ALL SIDEBANDS=(1,-1) SWEEPTYPE=RELATIVE \
             RELHARMNUM=1 FROM=PSS",
        ),
    ] {
        assert_eq!(
            format!("{:?}", analyses(statements)),
            format!("{:?}", dot_analyses(cards)),
            "{statements}"
        );
    }
}

/// Counts Spectre gives as parameters hold for whatever value the parameter
/// takes: the harmonics an `hb` keeps for the sidebands after it, and the
/// sidebands no more than those harmonics.
#[test]
fn a_harmonic_count_given_as_a_parameter_is_doubled_and_bounded_as_a_number_is() {
    for (statements, cards) in [
        (
            "parameters hh=8 sb=3\n\
             hb1 hb funds=[\"frf\"] maxharms=[hh]\n\
             hbac1 hbac start=1k stop=100k dec=5 maxsideband=sb",
            ".HB 1Meg HARMS=8 SOURCE1=VVRF\n\
             .PAC DEC 5 1k 100k INPUT=VVRF PACMAG=1 MAXSIDEBAND=3 FROM=HB",
        ),
        (
            "parameters hh=8 sb=6\n\
             hb1 hb funds=[\"frf\"] maxharms=[hh]\n\
             hbac1 hbac start=1k stop=100k dec=5 maxsideband=sb",
            ".HB 1Meg HARMS=12 SOURCE1=VVRF\n\
             .PAC DEC 5 1k 100k INPUT=VVRF PACMAG=1 MAXSIDEBAND=6 FROM=HB",
        ),
        (
            "parameters hh=4 sb=9\n\
             hb1 hb funds=[\"frf\"] maxharms=[hh]\n\
             hbac1 hbac start=1k stop=100k dec=5 maxsideband=sb",
            ".HB 1Meg HARMS=8 SOURCE1=VVRF\n\
             .PAC DEC 5 1k 100k INPUT=VVRF PACMAG=1 MAXSIDEBAND=4 FROM=HB",
        ),
        (
            "parameters hh=5\n\
             hb1 hb funds=[\"frf\"] maxharms=[hh]\n\
             hn1 (out 0) hbnoise start=1k stop=100k dec=5",
            ".HB 1Meg HARMS=10 SOURCE1=VVRF\n\
             .PNOISE DEC 5 1k 100k OUT=V(out) MAXSIDEBAND=5 FROM=HB",
        ),
        // The widest of the analyses after it sets what the `hb` keeps.
        (
            "parameters sb=2\n\
             hb1 hb funds=[\"frf\"] maxharms=[6]\n\
             hbac1 hbac start=1k stop=100k dec=5 maxsideband=sb\n\
             hn1 (out 0) hbnoise start=1k stop=100k dec=5 maxsideband=4",
            ".HB 1Meg HARMS=8 SOURCE1=VVRF\n\
             .PAC DEC 5 1k 100k INPUT=VVRF PACMAG=1 MAXSIDEBAND=2 FROM=HB\n\
             .PNOISE DEC 5 1k 100k OUT=V(out) MAXSIDEBAND=4 FROM=HB",
        ),
        (
            "parameters sb=7\n\
             hb1 hb funds=[\"frf\"] maxharms=[6]\n\
             hbac1 hbac start=1k stop=100k dec=5 maxsideband=sb\n\
             hn1 (out 0) hbnoise start=1k stop=100k dec=5 maxsideband=4",
            ".HB 1Meg HARMS=12 SOURCE1=VVRF\n\
             .PAC DEC 5 1k 100k INPUT=VVRF PACMAG=1 MAXSIDEBAND=6 FROM=HB\n\
             .PNOISE DEC 5 1k 100k OUT=V(out) MAXSIDEBAND=4 FROM=HB",
        ),
    ] {
        assert_eq!(
            format!("{:?}", analyses(statements)),
            format!("{:?}", dot_analyses(cards)),
            "{statements}"
        );
    }
}

/// Two tones, each named by the source that drives it; the first also
/// carries the periodic small-signal drive.
const TWO_TONE: &str = "simulator lang=spectre\n\
    VRF (in 0) vsource type=sine ampl=0.1 freq=1M fundname=\"frf\" pacmag=1\n\
    VLO (lo 0) vsource type=sine ampl=1 freq=1.1M fundname=\"flo\"\n\
    R1 (in out) resistor r=1k\n\
    R2 (lo out) resistor r=1k\n\
    C1 (out 0) capacitor c=1n\n";

/// The same circuit in SPICE, named as the Spectre one lowers.
const DOT_TWO_TONE: &str = "dot spelling\n\
    VVRF in 0 SIN(0 0.1 1Meg)\n\
    VVLO lo 0 SIN(0 1 1.1Meg)\n\
    R1 in out 1k\n\
    R2 lo out 1k\n\
    C1 out 0 1n\n";

#[test]
fn a_several_tone_hb_solves_each_tone_apart_and_reads_sidebands_as_tone_vectors() {
    for (statements, cards) in [
        // Each tone keeps its own harmonics and its own phase; each source
        // runs at its own frequency, so the card names none.
        (
            "hb1 hb funds=[\"frf\" \"flo\"] maxharms=[3 2]",
            ".QPSS 1Meg 1.1Meg HARMS=(3,2)",
        ),
        // Unsaid, Spectre keeps one harmonic of each of several tones.
        (
            "hb1 hb funds=[\"frf\" \"flo\"]",
            ".QPSS 1Meg 1.1Meg HARMS=(1,1)",
        ),
        (
            "parameters hh=4\nhb1 hb funds=[\"flo\" \"frf\"] maxharms=[hh 2]",
            ".QPSS 1.1Meg 1Meg HARMS=(4,2)",
        ),
        // Noise at the swept frequency folds in from every sideband the
        // `hb` keeps, the first tone's within maxsideband.
        (
            "hb1 hb funds=[\"flo\" \"frf\"] maxharms=[3 2]\n\
             hn1 (out 0) hbnoise start=1k stop=100k dec=5",
            ".QPSS 1.1Meg 1Meg HARMS=(3,2)\n\
             .QPNOISE DEC 5 1k 100k OUT=V(out) OUTLATTICE=(0,0) FROM=QPSS",
        ),
        (
            "hb1 hb funds=[\"flo\" \"frf\"] maxharms=[3 2]\n\
             hn1 (out 0) hbnoise start=1k stop=100k dec=5 maxsideband=9 noiseout=[usb]",
            ".QPSS 1.1Meg 1Meg HARMS=(3,2)\n\
             .QPNOISE DEC 5 1k 100k OUT=V(out) OUTLATTICE=(0,0) FROM=QPSS",
        ),
        (
            "hb1 hb funds=[\"flo\" \"frf\"] maxharms=[3 2]\n\
             hn1 (out 0) hbnoise start=1k stop=100k dec=5 maxsideband=1",
            ".QPSS 1.1Meg 1Meg HARMS=(3,2)\n\
             .QPNOISE DEC 5 1k 100k OUT=V(out) OUTLATTICE=(0,0) MINLATTICE=(-1,-2) \
             MAXLATTICE=(1,2) FROM=QPSS",
        ),
        // A relative sweep reads the output at its offset from a harmonic
        // vector, and refers the noise to the input sideband counted from
        // the output.
        (
            "hb1 hb funds=[\"flo\" \"frf\"] maxharms=[3 2]\n\
             hn1 (out 0) hbnoise start=1k stop=100k dec=5 sweeptype=relative relharmvec=[1 0] \
             maxsideband=1 iprobe=VRF refsideband=[-1 1]",
            ".QPSS 1.1Meg 1Meg HARMS=(3,2)\n\
             .QPNOISE DEC 5 1k 100k OUT=V(out) OUTLATTICE=(1,0) AXIS=OFFSET SOURCE=VVRF \
             INLATTICE=(0,1) MINLATTICE=(0,-2) MAXLATTICE=(2,2) FROM=QPSS",
        ),
        // Unsaid, the input sideband is the output's.
        (
            "hb1 hb funds=[\"flo\" \"frf\"] maxharms=[3 2]\n\
             hn1 (out 0) hbnoise start=1k stop=100k dec=5 iprobe=VRF",
            ".QPSS 1.1Meg 1Meg HARMS=(3,2)\n\
             .QPNOISE DEC 5 1k 100k OUT=V(out) OUTLATTICE=(0,0) SOURCE=VVRF INLATTICE=(0,0) \
             FROM=QPSS",
        ),
        // The drive is the source carrying pacmag=, at the swept frequency,
        // and every node is reported at each sideband the hb keeps.
        (
            "hb1 hb funds=[\"flo\" \"frf\"] maxharms=[3 2]\n\
             ha1 hbac start=1k stop=100k dec=5",
            ".QPSS 1.1Meg 1Meg HARMS=(3,2)\n\
             .QPAC DEC 5 1k 100k SOURCE=VVRF INLATTICE=(0,0) MAG=1 FROM=QPSS",
        ),
        (
            "hb1 hb funds=[\"flo\" \"frf\"] maxharms=[3 2]\n\
             ha1 hbac start=1k stop=100k dec=5 maxsideband=1",
            ".QPSS 1.1Meg 1Meg HARMS=(3,2)\n\
             .QPAC DEC 5 1k 100k SOURCE=VVRF INLATTICE=(0,0) MINLATTICE=(-1,-2) \
             MAXLATTICE=(1,2) MAG=1 FROM=QPSS",
        ),
        // A relative sweep drives at its offset from a harmonic vector, and
        // the sidebands are counted from the drive's.
        (
            "hb1 hb funds=[\"flo\" \"frf\"] maxharms=[3 2]\n\
             ha1 hbac start=1k stop=100k dec=5 sweeptype=relative relharmvec=[0 1] \
             maxsideband=1",
            ".QPSS 1.1Meg 1Meg HARMS=(3,2)\n\
             .QPAC DEC 5 1k 100k SOURCE=VVRF INLATTICE=(0,1) MINLATTICE=(-1,-1) \
             MAXLATTICE=(1,3) MAG=1 FROM=QPSS",
        ),
        // Every source's transfer, from each input sideband Spectre reads.
        (
            "hb1 hb funds=[\"flo\" \"frf\"] maxharms=[3 2]\n\
             hx1 (out 0) hbxf start=1k stop=100k dec=5",
            ".QPSS 1.1Meg 1Meg HARMS=(3,2)\n\
             .QPXF DEC 5 1k 100k OUT=V(out) OUTLATTICE=(0,0) SOURCES=ALL INLATTICES=ALL \
             FROM=QPSS",
        ),
        (
            "hb1 hb funds=[\"flo\" \"frf\"] maxharms=[3 2]\n\
             hx1 hbxf start=1k stop=100k dec=5 probe=VLO maxsideband=1 freqaxis=out",
            ".QPSS 1.1Meg 1Meg HARMS=(3,2)\n\
             .QPXF DEC 5 1k 100k OUT=I(VVLO) OUTLATTICE=(0,0) SOURCES=ALL MAXORDERS=(1,2) \
             FROM=QPSS",
        ),
        (
            "hb1 hb funds=[\"flo\" \"frf\"] maxharms=[2 1]\n\
             hx1 (out 0) hbxf start=1k stop=100k dec=5 sweeptype=relative relharmvec=[1 1] \
             maxsideband=1",
            ".QPSS 1.1Meg 1Meg HARMS=(2,1)\n\
             .QPXF DEC 5 1k 100k OUT=V(out) OUTLATTICE=(1,1) AXIS=OFFSET SOURCES=ALL \
             INLATTICES=((0,0),(0,1),(1,0),(1,1),(2,0),(2,1)) FROM=QPSS",
        ),
    ] {
        let lowered = spectre(TWO_TONE, statements)
            .unwrap_or_else(|error| panic!("{statements}: {error}"))
            .analyses;
        let dot = Netlist::parse(&format!("{DOT_TWO_TONE}{cards}\n.end\n"))
            .unwrap_or_else(|error| panic!("{cards}: {error}"))
            .analyses;
        assert_eq!(format!("{lowered:?}"), format!("{dot:?}"), "{statements}");
    }

    // A drive at a phase keeps it, in degrees as Spectre's pacphase= is.
    let phased = TWO_TONE.replace("pacmag=1", "pacmag=0.5 pacphase=30");
    let statements = "hb1 hb funds=[\"flo\" \"frf\"] maxharms=[3 2]\n\
                      ha1 hbac start=1k stop=100k dec=5";
    let cards = ".QPSS 1.1Meg 1Meg HARMS=(3,2)\n\
                 .QPAC DEC 5 1k 100k SOURCE=VVRF INLATTICE=(0,0) MAG=0.5 PHASE=30 FROM=QPSS";
    let lowered = spectre(&phased, statements)
        .unwrap_or_else(|error| panic!("{statements}: {error}"))
        .analyses;
    let dot = Netlist::parse(&format!("{DOT_TWO_TONE}{cards}\n.end\n"))
        .unwrap_or_else(|error| panic!("{cards}: {error}"))
        .analyses;
    assert_eq!(format!("{lowered:?}"), format!("{dot:?}"), "{statements}");

    for (statements, expected) in [
        (
            "hb1 hb funds=[\"frf\" \"flo\"]\n\
             hn1 (out 0) hbnoise start=1k stop=100k dec=5 sweeptype=relative relharmnum=1",
            "gives relharmnum=1, a harmonic of one tone, and the hb before it solves 2 tones; \
             name the harmonic of each as relharmvec=[...]",
        ),
        (
            "hb1 hb funds=[\"frf\" \"flo\"]\n\
             hn1 (out 0) hbnoise start=1k stop=100k dec=5 sweeptype=relative",
            "sweeps relative to a harmonic it does not name; give relharmvec=[...] with one \
             harmonic for each of the 2 tones",
        ),
        (
            "hb1 hb funds=[\"frf\" \"flo\"]\n\
             hn1 (out 0) hbnoise start=1k stop=100k dec=5 sweeptype=relative relharmvec=[1]",
            "gives relharmvec=[1], 1 harmonic; the hb before it solves 2 tones, so give one \
             harmonic for each",
        ),
        (
            "hb1 hb funds=[\"frf\" \"flo\"]\n\
             hn1 (out 0) hbnoise start=1k stop=100k dec=5 relharmvec=[1 0]",
            "names the harmonic of a relative sweep for an absolute one",
        ),
        (
            "hb1 hb funds=[\"frf\" \"flo\"]\n\
             hn1 (out 0) hbnoise start=1k stop=100k dec=5 iprobe=VRF refsideband=[1]",
            "gives refsideband=[1], 1 harmonic; the hb before it solves 2 tones, so give one \
             harmonic for each",
        ),
        (
            "hb1 hb funds=[\"frf\" \"flo\"]\n\
             hx1 (out 0) hbxf start=1k stop=100k dec=5 freqaxis=in",
            "gives freqaxis=in; RSpice states a several-tone transfer against its output \
             frequency, which is Spectre's freqaxis=out",
        ),
        (
            "hb1 hb funds=[\"frf\" \"flo\"]\n\
             hx1 (out 0) hbxf start=1k stop=100k dec=5 sidevec=[1]",
            "gives sidevec=[1], sidebands of one tone, and the hb before it solves 2 tones",
        ),
        (
            "parameters hh=2\nhb1 hb funds=[\"flo\" \"frf\"] maxharms=[hh 1]\n\
             hx1 (out 0) hbxf start=1k stop=100k dec=5 sweeptype=relative relharmvec=[1 1] \
             maxsideband=1",
            "sweeps relative to a harmonic vector around an hb whose counts are not numbers",
        ),
    ] {
        let message = refusal(TWO_TONE, statements);
        assert!(message.contains(expected), "{statements}: {message}");
    }
}

#[test]
fn a_qpss_keeps_the_large_tone_out_to_the_clock_harmonics_its_analyses_read() {
    for (statements, cards) in [
        // Each tone keeps its maxharms=, 1 when unsaid.
        (
            "qp1 qpss funds=[\"frf\" \"flo\"] maxharms=[3 2]",
            ".QPSS 1Meg 1.1Meg HARMS=(3,2) HARMSTOL=1e-3",
        ),
        (
            "qp1 qpss funds=[\"flo\" \"frf\"]",
            ".QPSS 1.1Meg 1Meg HARMS=(1,1) HARMSTOL=1e-3",
        ),
        (
            "qp1 qpss funds=[\"frf\" \"flo\"] maxharms=[3 2] harmonicbalance=no tstab=0",
            ".QPSS 1Meg 1.1Meg HARMS=(3,2) HARMSTOL=1e-3",
        ),
        // A qpac reads the large tone's sidebands within clockmaxharm=, 7
        // when unsaid, so the steady state keeps that tone out to 7.
        (
            "qp1 qpss funds=[\"frf\" \"flo\"] maxharms=[3 2]\n\
             qa1 qpac start=1k stop=100k dec=5",
            ".QPSS 1Meg 1.1Meg HARMS=(7,2) HARMSTOL=1e-3\n\
             .QPAC DEC 5 1k 100k SOURCE=VVRF INLATTICE=(0,0) MAG=1 FROM=QPSS",
        ),
        (
            "qp1 qpss funds=[\"frf\" \"flo\"] maxharms=[3 2]\n\
             qa1 qpac start=1k stop=100k dec=5 clockmaxharm=2 freqaxis=absout",
            ".QPSS 1Meg 1.1Meg HARMS=(3,2) HARMSTOL=1e-3\n\
             .QPAC DEC 5 1k 100k SOURCE=VVRF INLATTICE=(0,0) MINLATTICE=(-2,-2) \
             MAXLATTICE=(2,2) MAG=1 FROM=QPSS",
        ),
        (
            "qp1 qpss funds=[\"frf\" \"flo\"] maxharms=[10 2]\n\
             qa1 qpac start=1k stop=100k dec=5",
            ".QPSS 1Meg 1.1Meg HARMS=(10,2) HARMSTOL=1e-3\n\
             .QPAC DEC 5 1k 100k SOURCE=VVRF INLATTICE=(0,0) MINLATTICE=(-7,-2) \
             MAXLATTICE=(7,2) MAG=1 FROM=QPSS",
        ),
        // A relative sweep drives at its offset from a harmonic vector.
        (
            "qp1 qpss funds=[\"frf\" \"flo\"] maxharms=[3 2]\n\
             qa1 qpac start=1k stop=100k dec=5 sweeptype=relative relharmvec=[0 1] \
             clockmaxharm=1",
            ".QPSS 1Meg 1.1Meg HARMS=(3,2) HARMSTOL=1e-3\n\
             .QPAC DEC 5 1k 100k SOURCE=VVRF INLATTICE=(0,1) MINLATTICE=(-1,-1) \
             MAXLATTICE=(1,3) MAG=1 FROM=QPSS",
        ),
        // Noise folds in from the same sidebands.
        (
            "qp1 qpss funds=[\"frf\" \"flo\"] maxharms=[3 2]\n\
             qn1 (out 0) qpnoise start=1k stop=100k dec=5 clockmaxharm=3 noiseout=usb",
            ".QPSS 1Meg 1.1Meg HARMS=(3,2) HARMSTOL=1e-3\n\
             .QPNOISE DEC 5 1k 100k OUT=V(out) OUTLATTICE=(0,0) FROM=QPSS",
        ),
        (
            "qp1 qpss funds=[\"frf\" \"flo\"] maxharms=[3 2]\n\
             qn1 (out 0) qpnoise start=1k stop=100k dec=5 sweeptype=relative relharmvec=[1 0] \
             clockmaxharm=1 iprobe=VRF refsideband=[-1 1] refsidebandoption=individual",
            ".QPSS 1Meg 1.1Meg HARMS=(3,2) HARMSTOL=1e-3\n\
             .QPNOISE DEC 5 1k 100k OUT=V(out) OUTLATTICE=(1,0) AXIS=OFFSET SOURCE=VVRF \
             INLATTICE=(0,1) MINLATTICE=(0,-2) MAXLATTICE=(2,2) FROM=QPSS",
        ),
        // Every source's transfer, from each input sideband.
        (
            "qp1 qpss funds=[\"frf\" \"flo\"] maxharms=[3 2]\n\
             qx1 (out 0) qpxf start=1k stop=100k dec=5 freqaxis=out",
            ".QPSS 1Meg 1.1Meg HARMS=(7,2) HARMSTOL=1e-3\n\
             .QPXF DEC 5 1k 100k OUT=V(out) OUTLATTICE=(0,0) SOURCES=ALL INLATTICES=ALL \
             FROM=QPSS",
        ),
        (
            "qp1 qpss funds=[\"frf\" \"flo\"] maxharms=[3 2]\n\
             qx1 qpxf start=1k stop=100k dec=5 probe=VLO clockmaxharm=1 freqaxis=out \
             stimuli=sources",
            ".QPSS 1Meg 1.1Meg HARMS=(3,2) HARMSTOL=1e-3\n\
             .QPXF DEC 5 1k 100k OUT=I(VVLO) OUTLATTICE=(0,0) SOURCES=ALL MAXORDERS=(1,2) \
             FROM=QPSS",
        ),
        // The steady state keeps the widest bound of the analyses after it,
        // and a later qpss starts afresh.
        (
            "qp1 qpss funds=[\"frf\" \"flo\"] maxharms=[3 2]\n\
             qa1 qpac start=1k stop=100k dec=5 clockmaxharm=4\n\
             qn1 (out 0) qpnoise start=1k stop=100k dec=5 clockmaxharm=5",
            ".QPSS 1Meg 1.1Meg HARMS=(5,2) HARMSTOL=1e-3\n\
             .QPAC DEC 5 1k 100k SOURCE=VVRF INLATTICE=(0,0) MINLATTICE=(-4,-2) \
             MAXLATTICE=(4,2) MAG=1 FROM=QPSS\n\
             .QPNOISE DEC 5 1k 100k OUT=V(out) OUTLATTICE=(0,0) FROM=QPSS",
        ),
        (
            "qp1 qpss funds=[\"frf\" \"flo\"] maxharms=[3 2]\n\
             qa1 qpac start=1k stop=100k dec=5 clockmaxharm=5\n\
             qp2 qpss funds=[\"frf\" \"flo\"] maxharms=[2 1]\n\
             qn1 (out 0) qpnoise start=1k stop=100k dec=5 clockmaxharm=1",
            ".QPSS 1Meg 1.1Meg HARMS=(5,2) HARMSTOL=1e-3\n\
             .QPAC DEC 5 1k 100k SOURCE=VVRF INLATTICE=(0,0) MAG=1 FROM=QPSS\n\
             .QPSS 1Meg 1.1Meg HARMS=(2,1) HARMSTOL=1e-3\n\
             .QPNOISE DEC 5 1k 100k OUT=V(out) OUTLATTICE=(0,0) MINLATTICE=(-1,-1) \
             MAXLATTICE=(1,1) FROM=QPSS",
        ),
        // A bound given as a parameter is carried as one.
        (
            "parameters ch=9\n\
             qp1 qpss funds=[\"frf\" \"flo\"] maxharms=[3 2]\n\
             qa1 qpac start=1k stop=100k dec=5 clockmaxharm=ch",
            ".QPSS 1Meg 1.1Meg HARMS=(9,2) HARMSTOL=1e-3\n\
             .QPAC DEC 5 1k 100k SOURCE=VVRF INLATTICE=(0,0) MINLATTICE=(-9,-2) \
             MAXLATTICE=(9,2) MAG=1 FROM=QPSS",
        ),
    ] {
        let lowered = spectre(TWO_TONE, statements)
            .unwrap_or_else(|error| panic!("{statements}: {error}"))
            .analyses;
        let dot = Netlist::parse(&format!("{DOT_TWO_TONE}{cards}\n.end\n"))
            .unwrap_or_else(|error| panic!("{cards}: {error}"))
            .analyses;
        assert_eq!(format!("{lowered:?}"), format!("{dot:?}"), "{statements}");
    }

    let qpss = "qp1 qpss funds=[\"frf\" \"flo\"] maxharms=[3 2]\n";
    for (statements, expected) in [
        (
            "qp1 (out 0) qpss funds=[\"frf\" \"flo\"]".to_owned(),
            "names oscillator nodes, and RSpice reads a Spectre qpss of driven tones only",
        ),
        (
            "qp1 qpss funds=[\"frf\" \"flo\"] harmonicbalance=yes".to_owned(),
            "gives harmonicbalance=yes, which solves every tone by harmonic balance as Spectre's \
             hb does; write it as an hb with the same funds= and maxharms=",
        ),
        (
            "qp1 qpss funds=[\"frf\" \"flo\"] flexbalance=yes".to_owned(),
            "gives flexbalance=yes",
        ),
        (
            "qp1 qpss funds=[\"frf\" \"flo\"] tstab=1u".to_owned(),
            "gives tstab=1u, a transient before the steady state; RSpice's .QPSS solves the \
             steady state directly, so remove tstab=",
        ),
        (
            "qp1 qpss funds=[\"frf\" \"flo\"] fundfreqs=[1M 1.1M]".to_owned(),
            "gives fundfreqs=[1M 1.1M], and a qpss reads each tone's frequency from the sources \
             naming it with fundname=",
        ),
        (
            "qp1 qpss funds=[\"frf\" \"flo\"] maxharms=[3]".to_owned(),
            "lists 1 harmonic count in maxharms= for 2 fundamentals; give one for each",
        ),
        (
            "qp1 qpss funds=[\"frf\" \"flo\"] errpreset=moderate".to_owned(),
            "Spectre qpss statement 'qp1' has unsupported parameters: errpreset",
        ),
        (
            "qa1 qpac start=1k stop=100k dec=5".to_owned(),
            "Spectre qpac analysis 'qa1' follows no qpss analysis in this file",
        ),
        (
            format!("{qpss}qa1 qpac start=1k stop=100k dec=5 sidevec=[-1 0 1]"),
            "lists its sidebands in sidevec=[-1 0 1]; RSpice reads the large tone's sidebands \
             within clockmaxharm= and every other tone's within the qpss's maxharms=",
        ),
        (
            format!("{qpss}qa1 qpac start=1k stop=100k dec=5 freqaxis=in"),
            "gives freqaxis=in; RSpice reports each sideband against its own output frequency, \
             which is Spectre's freqaxis=absout",
        ),
        (
            format!("{qpss}qa1 qpac start=1k stop=100k dec=5 sweeptype=relative relharmnum=1"),
            "gives relharmnum=1, a harmonic of one tone, and the qpss before it solves 2 tones",
        ),
        (
            format!("{qpss}qa1 qpac start=1k stop=100k dec=5 sweeptype=relative relharmvec=[1]"),
            "gives relharmvec=[1], 1 harmonic; the qpss before it solves 2 tones",
        ),
        (
            format!(
                "{qpss}qn1 (out 0) qpnoise start=1k stop=100k dec=5 iprobe=VRF refsideband=[1]"
            ),
            "gives refsideband=[1], 1 harmonic; the qpss before it solves 2 tones",
        ),
        (
            format!("{qpss}qn1 qpnoise start=1k stop=100k dec=5 oprobe=R1"),
            "measures the noise of oprobe='R1'; RSpice measures periodic noise at a node voltage",
        ),
        (
            format!("{qpss}qn1 (out 0) qpnoise start=1k stop=100k dec=5 noiseout=[usb am]"),
            "asks for noiseout=am",
        ),
        (
            format!("{qpss}qn1 (out 0) qpnoise start=1k stop=100k dec=5 refsideband=[0 0]"),
            "gives refsideband=, the input sideband of input-referred noise, without iprobe=",
        ),
        (
            format!("{qpss}qx1 (out 0) qpxf start=1k stop=100k dec=5 freqaxis=absin"),
            "gives freqaxis=absin; RSpice states a several-tone transfer against its output \
             frequency, which is Spectre's freqaxis=out",
        ),
        (
            format!("{qpss}qx1 (out 0) qpxf start=1k stop=100k dec=5"),
            "gives no freqaxis=, so Spectre states its transfers against the absolute input \
             frequency, freqaxis=absin; RSpice states a several-tone transfer against its output \
             frequency, so give freqaxis=out",
        ),
        (
            format!("{qpss}qx1 (out 0) qpxf start=1k stop=100k dec=5 stimuli=nodes_and_terminals"),
            "gives stimuli=nodes_and_terminals",
        ),
        (
            format!("{qpss}qx1 qpxf start=1k stop=100k dec=5 probe=R1"),
            "reads its transfers into probe='R1', which is not a voltage source or an iprobe",
        ),
        // RSpice reads a quasi-periodic analysis around the latest
        // quasi-periodic steady state, whichever statement solved it.
        (
            format!("{qpss}hb1 hb funds=[\"frf\" \"flo\"]\nqa1 qpac start=1k stop=100k dec=5"),
            "is solved around the qpss at line",
        ),
        (
            format!("hb1 hb funds=[\"frf\" \"flo\"]\n{qpss}ha1 hbac start=1k stop=100k dec=5"),
            "and the qpss at line",
        ),
    ] {
        let message = refusal(TWO_TONE, &statements);
        assert!(message.contains(expected), "{statements}: {message}");
    }
    let message = refusal(CIRCUIT, "qp1 qpss funds=[\"frf\"]");
    assert!(
        message.contains(
            "solves one tone, and RSpice's .QPSS solves two or more; analyse one tone with pss \
             or hb"
        ),
        "{message}"
    );
}

#[test]
fn a_periodic_statement_rspice_cannot_honour_is_refused_by_name() {
    for (statements, expected) in [
        (
            "pss1 pss fund=1M period=1u",
            "gives both fund= and period=, which state one period",
        ),
        ("pss1 pss harms=5", "requires fund= or period="),
        (
            "pss1 (out vdd) pss fund=1M",
            "detects its oscillation between 'out' and 'vdd'",
        ),
        (
            "pss1 pss fund=1M errpreset=moderate",
            "Spectre pss statement 'pss1' has unsupported parameters: errpreset",
        ),
        ("hb1 (out 0) hb funds=[\"frf\"]", "names oscillator nodes"),
        ("hb1 hb maxharms=[5]", "names no fundamental"),
        (
            "hb1 hb funds=[\"frf\" \"flo\"]",
            "names fundamental 'flo' in funds=, and no source in this file declares it",
        ),
        (
            "hb1 hb funds=[\"frf\"] maxharms=[3 4]",
            "lists 2 harmonic counts in maxharms= for 1 fundamental; give one for each",
        ),
        (
            "hb1 hb funds=[\"frf\"] fundfreqs=[1M 2M]",
            "names 1 fundamental in funds= and 2 frequencies in fundfreqs=",
        ),
        (
            "pac1 (out 0) pac start=1k stop=1M dec=5",
            "does not take a node list",
        ),
        (
            "hbac1 hbac start=1k stop=1M dec=5",
            "Spectre hbac analysis 'hbac1' follows no hb analysis in this file",
        ),
        (
            "pss1 pss fund=1M\npac1 pac start=1k stop=1M dec=5 sidebands=[-1 0 1]",
            "unsupported parameters: sidebands",
        ),
        (
            "pss1 pss fund=1M\npac1 pac start=1k stop=1M dec=5 relharmnum=2",
            "names the harmonic of a relative sweep for an absolute one",
        ),
        (
            "pss1 pss fund=1M\npac1 pac start=1k stop=1M dec=5 sweeptype=sideways",
            "gives sweeptype=sideways; RSpice reads absolute, relative or unspecified",
        ),
        (
            "hb1 hb funds=[\"frf\"]\n\
             hbac1 hbac start=1k stop=1M dec=5 sweeptype=relative relharmvec=[1 1]",
            "gives relharmvec=[1 1], 2 harmonics",
        ),
        (
            "pss1 pss fund=1M\npn1 pnoise start=1k stop=1M dec=5 oprobe=R1",
            "measures the noise of oprobe='R1'",
        ),
        (
            "pss1 pss fund=1M\npn1 pnoise start=1k stop=1M dec=5",
            "Spectre pnoise analysis 'pn1' names no output",
        ),
        (
            "pss1 pss fund=1M\npn1 (out 0) pnoise start=1k stop=1M dec=5 noisetype=pmjitter",
            "asks for noisetype=pmjitter",
        ),
        (
            "pss1 pss fund=1M\npn1 (out 0) pnoise start=1k stop=1M dec=5 refsideband=-1",
            "gives refsideband=, the input sideband of input-referred noise, without iprobe=",
        ),
        (
            "pss1 pss fund=1M\npn1 (out 0) pnoise start=1k stop=1M dec=5 iprobe=R1",
            "names iprobe='R1', which is not an independent source",
        ),
        (
            "pss1 pss fund=1M\npn1 (out 0) pnoise start=1k stop=1M dec=5 noiseout=lsb",
            "asks for noiseout=lsb; RSpice reports a driven circuit's noise at the output \
             frequency, which is Spectre's usb, so give noiseout=usb",
        ),
        (
            "pss1 pss fund=1M\n\
             pn1 (out 0) pnoise start=1k stop=1M dec=5 iprobe=VRF refsidebandoption=freq",
            "gives refsidebandoption=freq; RSpice reads refsideband= as one sideband, which is \
             Spectre's individual",
        ),
        // An oscillator's noise is its phase noise, read at offsets from its
        // first harmonic; it has no input to refer it to.
        (
            "pss1 (out 0) pss fund=1M\n\
             pn1 (out 0) pnoise start=1k stop=1M dec=5 sweeptype=absolute",
            "sweeps absolute frequencies around an oscillator",
        ),
        (
            "pss1 (out 0) pss fund=1M\npn1 (out 0) pnoise start=1k stop=1M dec=5 iprobe=VRF",
            "names iprobe='VRF' around an oscillator; an oscillator has no input to refer its \
             noise to, so remove iprobe= and read its phase noise",
        ),
        (
            "pss1 (out 0) pss fund=1M\n\
             pn1 (out 0) pnoise start=1k stop=1M dec=5 noiseout=[usb am]",
            "asks for noiseout=am; RSpice reports an oscillator's phase noise and the output \
             noise it causes, not its amplitude noise, so give noiseout=pm",
        ),
        (
            "pss1 (out 0) pss fund=1M\n\
             pn1 (out 0) pnoise start=1k stop=1M dec=5 sweeptype=relative relharmnum=2",
            "sweeps relative to harmonic 2 of an oscillator",
        ),
        (
            "pss1 pss fund=1M\npx1 (out 0) pxf start=1k stop=1M dec=5 stimuli=nodes_and_terminals",
            "RSpice reads the transfer from every independent source, which is Spectre's \
             stimuli=sources",
        ),
        (
            "hb1 hb funds=[\"frf\"]\nhx1 hbxf start=1k stop=1M dec=5",
            "Spectre hbxf analysis 'hx1' names no output",
        ),
        (
            "hb1 hb funds=[\"frf\"]\nhx1 hbxf start=1k stop=1M dec=5 probe=R1",
            "reads its transfers into probe='R1', which is not a voltage source or an iprobe \
             declared in this file",
        ),
        (
            "hb1 hb funds=[\"frf\"]\nhx1 (out 0) hbxf start=1k stop=1M dec=5 probe=VDD",
            "names both a node list and probe=",
        ),
        (
            "hb1 hb funds=[\"frf\"]\n\
             hx1 (out 0) hbxf start=1k stop=1M dec=5 stimuli=nodes_and_terminals",
            "gives stimuli=nodes_and_terminals; RSpice reads the transfer from every independent \
             source",
        ),
        (
            "hb1 hb funds=[\"frf\"]\n\
             hx1 (out 0) hbxf start=1k stop=1M dec=5 maxsideband=2 sidevec=[1]",
            "gives both maxsideband= and sidevec=",
        ),
        (
            "hb1 hb funds=[\"frf\"] maxharms=[2]\n\
             hx1 (out 0) hbxf start=1k stop=1M dec=5 sidevec=[-3 0]",
            "gives sidevec=[-3 0], which names sideband -3, beyond the 2 harmonics the hb before \
             it keeps; RSpice reads no sideband past them, so give that hb maxharms=[3] or more",
        ),
        (
            "hb1 hb funds=[\"frf\"]\nhx1 (out 0) hbxf start=1k stop=1M dec=5 freqaxis=sideways",
            "gives freqaxis=sideways; RSpice reads absin, in or out",
        ),
    ] {
        let message = refusal(CIRCUIT, statements);
        assert!(message.contains(expected), "{statements}: {message}");
    }
}

#[test]
fn a_pac_drives_exactly_one_top_level_source_at_zero_phase() {
    let refused = |sources: &str| {
        refusal(
            &format!("simulator lang=spectre\n{sources}R1 (in out) resistor r=1k\n"),
            "pss1 pss fund=1M\npac1 pac start=1k stop=1M dec=5",
        )
    };
    assert!(
        refused("VRF (in 0) vsource dc=0\n")
            .contains("no source in this file carries one; set pacmag= on the source"),
    );
    // A zero pacmag= drives nothing, in Spectre and here.
    assert!(refused("VRF (in 0) vsource dc=0 pacmag=0\n").contains("no source in this file"));
    assert!(
        refused("VRF (in 0) vsource dc=0 pacmag=1\nVLO (out 0) vsource dc=0 pacmag=1\n")
            .contains("would drive 'VRF' and 'VLO' together")
    );
    assert!(
        refused("VRF (in 0) vsource dc=0 pacmag=1 pacphase=90\n")
            .contains("drives source 'VRF' at pacphase=90")
    );
    assert!(
        refused("subckt stage (a)\nVIN (a 0) vsource dc=0 pacmag=1\nends stage\nX1 (in) stage\n")
            .contains("drives source 'VIN' inside subcircuit 'stage'")
    );

    // Zero phase is the drive `.PAC` applies, so stating it is honoured.
    let lowered = spectre(
        "simulator lang=spectre\nVRF (in 0) vsource dc=0 pacmag=2 pacphase=0\n\
         R1 (in out) resistor r=1k\n",
        "pss1 pss fund=1M\npac1 pac start=1k stop=1M dec=5",
    )
    .unwrap_or_else(|error| panic!("{error}"))
    .analyses;
    let Some(AnalysisCommand::Pac(card)) = lowered.last() else {
        panic!("a .PAC card: {lowered:?}");
    };
    assert_eq!(card.input_source, "VVRF");
    assert_eq!(card.pac_magnitude, 2.0);
    assert_eq!(card.output_node, None);
}

#[test]
fn an_hb_reads_one_frequency_from_every_source_naming_a_fundamental() {
    let circuit =
        |sources: &str| format!("simulator lang=spectre\n{sources}R1 (in out) resistor r=1k\n");
    assert!(
        refusal(
            &circuit(
                "VA (in 0) vsource type=sine ampl=1 freq=1M fundname=\"frf\"\n\
                 VB (out 0) vsource type=sine ampl=1 freq=2M fundname=\"frf\"\n"
            ),
            "hb1 hb funds=[\"frf\"]",
        )
        .contains("sources 'VA' and 'VB' declare fundamental 'frf' at freq=1M and freq=2M")
    );
    assert!(
        refusal(
            &circuit(
                "VA (in 0) vsource type=sine ampl=1 freq=1M fundname=\"frf\"\n\
                 VB (out 0) vsource type=sine ampl=1 freq=2M fundname=\"flo\"\n"
            ),
            "hb1 hb funds=[\"frf\"]",
        )
        .contains(
            "source 'VB' declares fundname=\"flo\", which Spectre hb analysis 'hb1' leaves out"
        )
    );

    // Two sources at one frequency, however each writes it, share the tone,
    // which then names neither.
    let lowered = spectre(
        &circuit(
            "VA (in 0) vsource type=sine ampl=1 freq=1M fundname=\"frf\"\n\
             VB (out 0) vsource type=sine ampl=1 freq=1000k fundname=\"frf\"\n",
        ),
        "hb1 hb funds=[\"frf\"]",
    )
    .unwrap_or_else(|error| panic!("{error}"))
    .analyses;
    let [AnalysisCommand::Hb(card)] = lowered.as_slice() else {
        panic!("one .HB card: {lowered:?}");
    };
    assert_eq!(card.frequencies, vec![1.0e6]);
    assert!(card.sources.is_empty(), "{:?}", card.sources);
}
