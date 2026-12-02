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
    ] {
        let error = card(line).expect_err(line);
        assert!(error.contains(expected), "{line}: {error}");
    }
}

#[test]
fn a_spectre_qpsp_statement_is_refused_with_the_cards_to_write_instead() {
    let error = Netlist::parse_with_path(
        "simulator lang=spectre\n\
         R1 (a 0) resistor r=50\n\
         sp1 qpsp start=1k stop=1M dec=5\n",
        Path::new("qpsp.scs"),
    )
    .expect_err("Spectre qpsp is not lowered")
    .to_string();
    assert!(
        error.contains(
            "Spectre's quasi-periodic analyses are not lowered yet; write the circuit's \
             quasi-periodic analyses as RSpice .QPSS and .QPSP cards"
        ),
        "{error}"
    );
}
