use crate::netlist::{AnalysisCommand, Netlist, QpacSweep, QpspCard, QpspCardLattices};
use std::path::Path;

fn card(line: &str) -> Result<QpspCard, String> {
    let deck = format!("qpsp\nR1 a 0 50\n{line}\n.end\n");
    let netlist = Netlist::parse(&deck).map_err(|error| error.to_string())?;
    match netlist.analyses.as_slice() {
        [AnalysisCommand::Qpsp(card)] => Ok(card.as_ref().clone()),
        other => panic!("expected one .QPSP card, found {other:?}"),
    }
}

#[test]
fn a_qpsp_card_reads_back_as_the_card_it_writes() {
    for line in [
        ".QPSP LIN 3 0 2MEG",
        ".QPSP DEC 5 1k 1MEG PORTS=(2,1)",
        ".QPSP OCT 2 8 32 LATTICES=((0,0),(1,-1),(-1,1))",
        ".QPSP LIST=(0,1000,25000) LATTICES=ALL SOLVER=KRYLOV KRYLOVRESTART=12 KRYLOVCYCLES=7",
        ".QPSP LIN 2 1 2 LATTICES=((0,0,0)) LINEARTOL=1e-11 IABSTOL=1e-14 VABSTOL=1e-11 FROM=QPSS",
        ".QPSP LIN 1 1k 1k MIXEDMODE=YES DONOISE=NO",
        ".QPSP LIN 1 1k 1k DONOISE=YES NOISEIN=1 NOISEOUT=2",
        ".QPSP LIN 1 1k 1k DONOISE=YES NOISEIN=1 NOISEOUT=2 TREF=290 TUNUSED=PORTS",
        ".QPSP LIN 1 1k 1k MIXEDMODE=1 DONOISE=YES NOISEIN=1 NOISEOUT=3 \
         NOISEINLATTICE=(-1,0) NOISEOUTLATTICE=(1,-1) IMAGELATTICE=(1,0) TREF=300.15 TUNUSED=0",
    ] {
        let parsed = card(line).unwrap();
        let written = parsed.to_spice();
        assert_eq!(card(&written).unwrap(), parsed, "{line} wrote {written}");
    }
    let parsed = card(".QPSP DEC 5 1k 1MEG PORTS=(2,1) LATTICES=((0,0),(1,-1))").unwrap();
    assert_eq!(parsed.ports, [2, 1]);
    assert_eq!(
        parsed.lattices,
        QpspCardLattices::Listed(vec![vec![0, 0], vec![1, -1]])
    );
    assert!(matches!(parsed.sweep, QpacSweep::Generated(_)));
    let default = card(".QPSP LIN 1 1k 1k").unwrap();
    assert_eq!(default.lattices, QpspCardLattices::Zero);
    assert!(default.ports.is_empty());
    assert_eq!(
        card(".QPSP LIST=(10,20) LATTICES=ALL").unwrap().lattices,
        QpspCardLattices::All
    );
    assert_eq!(default.mixed_mode, None);
    assert_eq!(default.donoise, None);
    assert_eq!(default.noise_input_port, None);
}

#[test]
fn a_qpsp_card_reads_its_port_noise_and_mixed_mode_keywords() {
    let parsed = card(
        ".QPSP LIN 1 1k 1k MIXEDMODE=YES DONOISE=YES NOISEIN=1 NOISEOUT=3 \
         NOISEINLATTICE=(-1,0) NOISEOUTLATTICE=(1,-1) IMAGELATTICE=(1,0) TREF=300.15 TUNUSED=0",
    )
    .unwrap();
    assert_eq!(parsed.mixed_mode, Some(true));
    assert_eq!(parsed.donoise, Some(true));
    assert_eq!(
        (parsed.noise_input_port, parsed.noise_output_port),
        (Some(1), Some(3))
    );
    assert_eq!(parsed.noise_input_lattice, Some(vec![-1, 0]));
    assert_eq!(parsed.noise_output_lattice, Some(vec![1, -1]));
    assert_eq!(parsed.image_lattice, Some(vec![1, 0]));
    assert_eq!(parsed.reference_temperature, Some(300.15));
    assert_eq!(parsed.unused_temperature, Some(0.0));
    assert_eq!(parsed.unused_at_ports, None);
    let at_ports =
        card(".QPSP LIN 1 1k 1k DONOISE=YES NOISEIN=1 NOISEOUT=2 TUNUSED=ports").unwrap();
    assert_eq!(
        (at_ports.unused_temperature, at_ports.unused_at_ports),
        (None, Some(true))
    );
}

#[test]
fn a_qpsp_card_refuses_what_it_cannot_run_with_what_to_change() {
    for (line, expected) in [
        (
            ".QPSP DEC 5 0 1MEG",
            "the start frequency must be positive for DEC and OCT",
        ),
        (".QPSP LIN 5 -1 1MEG", "not negative for LIN"),
        (
            ".QPSP LIN 5 2MEG 1MEG",
            "stop frequency is below the start frequency",
        ),
        (".QPSP LIST=(10,-5)", "must not be negative"),
        (".QPSP LIST=(10,10)", "strictly increasing"),
        (
            ".QPSP LIN 1 1 1 PORTS=(1,1)",
            "port 1 is listed twice in PORTS=",
        ),
        (
            ".QPSP LIN 1 1 1 LATTICES=((0,0),(1))",
            "one coordinate per .QPSS tone",
        ),
        (".QPSP LIN 1 1 1 LATTICES=((1))", "at least two"),
        (
            ".QPSP LIN 1 1 1 LATTICES=((1,0),(1,0))",
            "sideband (1,0) is listed twice in LATTICES=",
        ),
        (".QPSP LIN 1 1 1 MAG=1", "MAG"),
        (".QPSP LIN 1 1 1 MIXEDMODE=MAYBE", "MIXEDMODE"),
        (
            ".QPSP LIN 1 1 1 DONOISE=YES NOISEIN=0 NOISEOUT=2",
            "NOISEIN",
        ),
        (
            ".QPSP LIN 1 1 1 DONOISE=YES NOISEIN=1",
            "noise parameters are read between the channels NOISEIN= and NOISEOUT= name; give \
             both",
        ),
        (
            ".QPSP LIN 1 1 1 DONOISE=YES TREF=300",
            "NOISEIN= and NOISEOUT= name; give both",
        ),
        (
            ".QPSP LIN 1 1 1 DONOISE=YES NOISEIN=1 NOISEOUT=2 NOISEINLATTICE=(1)",
            "NOISEINLATTICE= needs one coordinate per .QPSS tone, at least two",
        ),
        (
            ".QPSP LIN 1 1 1 DONOISE=YES NOISEIN=1 NOISEOUT=2 TREF=0",
            "TREF",
        ),
        (
            ".QPSP LIN 1 1 1 DONOISE=YES NOISEIN=1 NOISEOUT=2 TUNUSED=-1",
            "TUNUSED",
        ),
        (
            ".QPSP LIN 1 1 1 DONOISE=YES NOISEIN=1 NOISEOUT=2 TUNUSED=290 TUNUSED=PORTS",
            "TUNUSED= is given twice, as a temperature and as PORTS; give one",
        ),
        (
            ".QPSP LIN 1 1 1 DONOISE=YES TUNUSED=PORTS",
            "NOISEIN= and NOISEOUT= name; give both",
        ),
    ] {
        let error = card(line).expect_err(line);
        assert!(error.contains(expected), "{line}: {error}");
    }
}

#[test]
fn a_spectre_qpsp_statement_is_read_around_the_qpss_before_it() {
    let error = Netlist::parse_with_path(
        "simulator lang=spectre\n\
         R1 (a 0) resistor r=50\n\
         sp1 qpsp start=1k stop=1M dec=5\n",
        Path::new("qpsp.scs"),
    )
    .expect_err("a qpsp with no qpss before it is refused")
    .to_string();
    assert!(
        error.contains(
            "Spectre qpsp analysis 'sp1' follows no qpss analysis in this file; it is solved \
             around the quasi-periodic steady state of the qpss before it"
        ),
        "{error}"
    );
}
