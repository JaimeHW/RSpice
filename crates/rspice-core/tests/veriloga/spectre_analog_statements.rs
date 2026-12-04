//! Native Spectre analog statements: what the adapter lowers, and what it
//! refuses by name.
//!
//! The adapter answers every refusal from one construct inventory, so a
//! recognized-but-unsupported construct says why and an unrecognized one says
//! it is unknown. These tests drive that from the outside: through lowered
//! netlists, executed results, and refusal text.

use std::path::PathBuf;

use rspice_core::engine::{Engine, SimulationConfig};
use rspice_core::library::adapt_spectre_model_library;
use rspice_core::netlist::{AnalysisCommand, ElementKind, Netlist};

fn spectre_root(name: &str) -> PathBuf {
    std::env::temp_dir().join(format!("rspice_spectre_statements_{name}.scs"))
}

/// A Verilog-A source that is really on disk, under a name of the test's
/// choosing.
///
/// `ahdl_include` resolves its path while the deck is read, against the file
/// that named it. A deck whose subject is what the adapter does with the
/// declaration therefore has to name a source that exists, or the parse ends
/// before the adapter's behaviour is visible at all.
struct DeclaredSource {
    path: PathBuf,
    directory: PathBuf,
}

impl DeclaredSource {
    fn write(stem: &str, module: &str) -> Self {
        let nonce = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .expect("system clock follows the Unix epoch")
            .as_nanos();
        let directory = std::env::temp_dir().join(format!(
            "rspice_spectre_source_{}_{nonce}",
            std::process::id()
        ));
        std::fs::create_dir_all(&directory).expect("create the Verilog-A source directory");
        let path = directory.join(format!("{stem}.va"));
        std::fs::write(
            &path,
            format!(
                "module {module}(a, k);\n\
                 \x20   inout a, k;\n\
                 \x20   electrical a, k;\n\
                 \x20   analog I(a, k) <+ V(a, k) / 1000.0;\n\
                 endmodule\n"
            ),
        )
        .expect("write the Verilog-A source");
        Self { path, directory }
    }

    fn quoted(&self) -> String {
        self.path.display().to_string().replace('\\', "/")
    }
}

impl Drop for DeclaredSource {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.path);
        let _ = std::fs::remove_dir(&self.directory);
    }
}

fn adapt(name: &str, source: &str) -> Netlist {
    Netlist::parse_with_path(source, &spectre_root(name))
        .unwrap_or_else(|error| panic!("Spectre source '{name}' must lower: {error}"))
}

fn refuse(name: &str, source: &str) -> String {
    Netlist::parse_with_path(source, &spectre_root(name))
        .err()
        .unwrap_or_else(|| panic!("Spectre source '{name}' must be refused"))
        .to_string()
}

fn engine() -> Engine {
    Engine::new(SimulationConfig::default())
}

fn corpus_root() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../..")
        .join("tests/xyce/Netlists/XDM/SPECTRE")
        .canonicalize()
        .expect("bundled Spectre corpus is present")
}

fn corpus_sources() -> Vec<(PathBuf, String)> {
    let mut sources = Vec::new();
    let mut pending = vec![corpus_root()];
    while let Some(directory) = pending.pop() {
        for entry in std::fs::read_dir(&directory).expect("corpus directory is readable") {
            let path = entry.expect("corpus entry is readable").path();
            if path.is_dir() {
                pending.push(path);
                continue;
            }
            let is_spectre = path
                .extension()
                .and_then(|extension| extension.to_str())
                .is_some_and(|extension| extension.eq_ignore_ascii_case("spectre"));
            if !is_spectre {
                continue;
            }
            let source = std::fs::read_to_string(&path).expect("corpus deck is UTF-8");
            sources.push((path, source));
        }
    }
    sources
}

/// The refusal text that means a construct had no entry in the inventory.
const UNKNOWN: &str = "unknown native Spectre";

#[test]
fn every_construct_in_the_bundled_corpus_is_classified() {
    let sources = corpus_sources();
    assert!(
        sources.len() >= 8,
        "the Spectre corpus sweep found only {} decks; the scan is broken",
        sources.len()
    );

    for (path, source) in sources {
        // The adapter must not change a source's line count, whatever it
        // decides about the statements inside it.
        if let Ok(adapted) = adapt_spectre_model_library(&path, &source) {
            assert_eq!(
                adapted.lines().count(),
                source.lines().count(),
                "{} changed line count",
                path.display()
            );
            continue;
        }
        let message = adapt_spectre_model_library(&path, &source)
            .expect_err("checked immediately above")
            .to_string();
        assert!(
            !message.contains(UNKNOWN),
            "{} contains a Spectre construct with no inventory entry: {message}",
            path.display()
        );
    }
}

#[test]
fn unknown_constructs_are_refused_as_unknown_in_every_namespace() {
    let master = refuse(
        "unknown-master",
        "simulator lang=spectre\nX1 (a b) frobnicate gain=2\n",
    );
    assert!(
        master.contains("unknown native Spectre instance master 'frobnicate'"),
        "{master}"
    );

    let family = refuse(
        "unknown-family",
        "simulator lang=spectre\nmodel mystery frobnicate gain=2\n",
    );
    assert!(
        family.contains("unknown native Spectre model family 'frobnicate'"),
        "{family}"
    );
}

#[test]
fn recognized_but_unsupported_constructs_say_why() {
    for (name, source, expected) in [
        (
            "ccvs",
            "simulator lang=spectre\nH1 (out 0 in 0) ccvs rm=100\n",
            "zero-volt probe",
        ),
        (
            "cccs",
            "simulator lang=spectre\nF1 (out 0 in 0) cccs gain=2\n",
            "zero-volt probe",
        ),
        (
            "envlp",
            "simulator lang=spectre\nenv1 envlp clockname=\"frf\" stop=1u\n",
            "state the envelope in SPICE as .HB and .ENVELOPE FREEZE=",
        ),
        (
            "options",
            "simulator lang=spectre\nmyopts options reltol=1e-3\n",
            "would change numerical results without saying so",
        ),
        (
            "altergroup",
            "simulator lang=spectre\naltergroup corner\n",
            "no ALTER variant axis",
        ),
    ] {
        let message = refuse(name, source);
        assert!(
            message.contains(expected) && !message.contains(UNKNOWN),
            "'{name}' must be refused with its recorded reason, got: {message}"
        );
    }
}

/// A Spectre deck's periodic statements reach the engine as the SPICE cards
/// that state them: `pss` and `hb` as `.PSS` and `.HB`, `pac` and `hbac` as
/// `.PAC` around them, `pnoise` and `hbnoise` as `.PNOISE`, and `hbxf` as the
/// every-source `.PXF`.
#[test]
fn periodic_analyses_lower_to_the_spice_cards_that_state_them() {
    let netlist = adapt(
        "periodic-analyses",
        "simulator lang=spectre\n\
         VRF (in 0) vsource type=sine ampl=0.1 freq=1M fundname=\"frf\" pacmag=1\n\
         R1 (in out) resistor r=1k\n\
         C1 (out 0) capacitor c=1n\n\
         pss1 pss fund=1M\n\
         pac1 pac start=1k stop=100k dec=5\n\
         pn1 (out 0) pnoise start=1k stop=100k dec=5\n\
         hb1 hb funds=[\"frf\"] maxharms=[8]\n\
         hbac1 hbac start=1k stop=100k dec=5 maxsideband=4\n\
         hn1 (out 0) hbnoise start=1k stop=100k dec=5 maxsideband=4\n\
         hx1 (out 0) hbxf start=1k stop=100k dec=5 maxsideband=4\n",
    );
    let kinds = netlist
        .analyses
        .iter()
        .map(|analysis| match analysis {
            AnalysisCommand::Pss(_) => ".PSS",
            AnalysisCommand::Hb(_) => ".HB",
            AnalysisCommand::Pac(card) => match card.source {
                rspice_core::netlist::PeriodicSourceSelector::Pss => ".PAC FROM=PSS",
                rspice_core::netlist::PeriodicSourceSelector::Hb => ".PAC FROM=HB",
                _ => ".PAC",
            },
            AnalysisCommand::Pnoise(card) => match card.source {
                rspice_core::netlist::PeriodicSourceSelector::Pss => ".PNOISE FROM=PSS",
                rspice_core::netlist::PeriodicSourceSelector::Hb => ".PNOISE FROM=HB",
                _ => ".PNOISE",
            },
            AnalysisCommand::Hbxf(_) => ".PXF SOURCES=ALL",
            other => panic!("a periodic statement lowered to {other:?}"),
        })
        .collect::<Vec<_>>();
    assert_eq!(
        kinds,
        [
            ".PSS",
            ".PAC FROM=PSS",
            ".PNOISE FROM=PSS",
            ".HB",
            ".PAC FROM=HB",
            ".PNOISE FROM=HB",
            ".PXF SOURCES=ALL"
        ]
    );
    rspice_core::execution::DeckPlan::from_netlist(&netlist, &Default::default())
        .expect("each small-signal analysis binds to the steady state before it");
}

/// Spectre's pxf reads the transfer from every source into one output
/// around the pss before it, as the every-source `.PXF` does with
/// `FROM=PSS`.
#[test]
fn every_source_transfers_around_a_pss_lower_onto_the_every_source_pxf() {
    let netlist = adapt(
        "pxf",
        "simulator lang=spectre\n\
         V1 (in 0) vsource type=sine ampl=1 freq=1M\n\
         R1 (in out) resistor r=1k\n\
         C1 (out 0) capacitor c=1n\n\
         pss1 pss fund=1M\n\
         pxf1 (out 0) pxf start=1k stop=1M dec=10\n",
    );
    let [AnalysisCommand::Pss(_), AnalysisCommand::Hbxf(card)] = netlist.analyses.as_slice() else {
        panic!(
            "a pss and its pxf lower to .PSS and .PXF: {:?}",
            netlist.analyses
        );
    };
    let written = Netlist::parse(
        "pxf\nR1 out 0 1k\n.PSS FUND=1Meg\n\
         .PXF DEC 10 1k 1Meg OUT=V(out) SOURCES=ALL MAXSIDEBAND=7 FROM=PSS\n.end\n",
    )
    .unwrap();
    let [_, AnalysisCommand::Hbxf(expected)] = written.analyses.as_slice() else {
        panic!("the hand-written cards parse: {:?}", written.analyses);
    };
    assert_eq!(card, expected);
    // As a pac does, a pxf with no pss before it lowers, and the plan refuses
    // it before anything solves.
    let alone = adapt(
        "pxf-alone",
        "simulator lang=spectre\nR1 (out 0) resistor r=1k\npxf1 (out 0) pxf start=1k stop=1M dec=10\n",
    );
    let message = rspice_core::execution::DeckPlan::from_netlist(&alone, &Default::default())
        .expect_err("a pxf with no pss before it has no steady state to read")
        .to_string();
    assert!(
        message.contains(".PXF requires") && message.contains(".PSS"),
        "{message}"
    );
}

/// A Spectre deck's loop gains, S-parameters and quasi-periodic statements
/// reach the engine as the SPICE cards that state them, each small-signal
/// one bound to the steady state before it: `stb` and `hbstb` as `.STB` at
/// the iprobe, `sp` as `.SP` over the ports, `qpss` as `.QPSS`, and `qpac`,
/// `qpnoise`, `qpxf` and `qpsp` around it. A one-tone hb reads only a deck
/// whose sources declare that one fundamental, so the quasi-periodic
/// statements, which read two, have a deck of their own.
#[test]
fn loop_gain_scattering_and_quasi_periodic_analyses_lower_to_the_cards_that_state_them() {
    let loop_gain = adapt(
        "port-and-loop-gain-analyses",
        "simulator lang=spectre\n\
         VRF (in 0) vsource type=sine ampl=0.1 freq=1M fundname=\"frf\" pacmag=1\n\
         IPRB0 (in a) iprobe\n\
         P1 (a 0) port num=1\n\
         P2 (out 0) port num=2\n\
         R1 (a out) resistor r=1k\n\
         C1 (out 0) capacitor c=1n\n\
         stb1 stb start=1k stop=100k dec=5 probe=IPRB0\n\
         sp1 sp start=1k stop=100k dec=5\n\
         hb1 hb funds=[\"frf\"] maxharms=[4]\n\
         hs1 hbstb start=1k stop=100k dec=5 probe=IPRB0\n",
    );
    let quasi_periodic = adapt(
        "port-and-quasi-periodic-analyses",
        "simulator lang=spectre\n\
         VRF (in 0) vsource type=sine ampl=0.1 freq=1M fundname=\"frf\" pacmag=1\n\
         VLO (lo 0) vsource type=sine ampl=1 freq=1.1M fundname=\"flo\"\n\
         P1 (in a) port num=1\n\
         P2 (out 0) port num=2\n\
         R1 (a out) resistor r=1k\n\
         R2 (lo out) resistor r=1k\n\
         C1 (out 0) capacitor c=1n\n\
         qp1 qpss funds=[\"frf\" \"flo\"] maxharms=[3 2]\n\
         qa1 qpac start=1k stop=100k dec=5 clockmaxharm=3\n\
         qx1 (out 0) qpxf start=1k stop=100k dec=5 clockmaxharm=3 freqaxis=out\n\
         qs1 qpsp start=1k stop=100k dec=5 donoise=no ports=[P1 P2] portharmsvec=[0 0 0 0]\n",
    );
    let kinds = |netlist: &Netlist| {
        netlist
            .analyses
            .iter()
            .map(|analysis| match analysis {
                AnalysisCommand::Stb { probe, carrier, .. } => {
                    assert_eq!(probe, "VIPRB0");
                    match carrier {
                        rspice_core::netlist::StbCarrier::OperatingPoint => ".STB",
                        rspice_core::netlist::StbCarrier::HarmonicBalance => ".STB FROM=HB",
                        rspice_core::netlist::StbCarrier::Shooting => ".STB FROM=PSS",
                    }
                }
                AnalysisCommand::Sp { .. } => ".SP",
                AnalysisCommand::Hb(_) => ".HB",
                AnalysisCommand::Qpss(_) => ".QPSS",
                AnalysisCommand::Qpac(_) => ".QPAC",
                AnalysisCommand::Qpxf(_) => ".QPXF",
                AnalysisCommand::Qpsp(_) => ".QPSP",
                other => panic!("a statement lowered to {other:?}"),
            })
            .collect::<Vec<_>>()
    };
    assert_eq!(kinds(&loop_gain), [".STB", ".SP", ".HB", ".STB FROM=HB"]);
    assert_eq!(kinds(&quasi_periodic), [".QPSS", ".QPAC", ".QPXF", ".QPSP"]);
    for netlist in [&loop_gain, &quasi_periodic] {
        rspice_core::execution::DeckPlan::from_netlist(netlist, &Default::default())
            .expect("each small-signal analysis binds to the steady state before it");
    }
}

/// A deck that compiles Verilog-A hands every master it does not know to the
/// module route, but an analysis statement names an analysis, not a module:
/// it is lowered or refused as the analysis it is rather than instantiated.
#[test]
fn an_analysis_in_a_deck_that_declares_verilog_a_is_never_a_module_instance() {
    let source = DeclaredSource::write("analysis_guard", "analysis_guard");
    let deck = |statement: &str| {
        format!(
            "simulator lang=spectre\n\
             ahdl_include \"{}\"\n\
             V1 (in 0) vsource dc=1 pacmag=1\n\
             x1 (in 0) analysis_guard\n\
             {statement}\n",
            source.quoted()
        )
    };
    for (name, statement, expected) in [
        (
            "hbac",
            "hbac1 hbac start=1k stop=1M dec=10",
            "Spectre hbac analysis 'hbac1' follows no hb analysis",
        ),
        (
            "hbstb",
            "hbstb1 hbstb start=1k stop=1G dec=10 probe=vprobe",
            "Spectre hbstb analysis 'hbstb1' names probe=vprobe, which is not an iprobe or a \
             vsource declared in this file",
        ),
        (
            "pz",
            "pz1 pz start=1 stop=1G",
            "unknown native Spectre instance master 'pz'",
        ),
    ] {
        let message = refuse(&format!("va-analysis-{name}"), &deck(statement));
        assert!(
            message.contains(expected),
            "'{name}' in a Verilog-A deck must be refused as an analysis, got: {message}"
        );
    }
    for (name, statement) in [
        ("hb", "hb1 hb fundfreqs=[1G] maxharms=[8]"),
        ("pss", "pss1 pss fund=1G harms=5"),
        ("pxf", "pxf1 (in 0) pxf start=1k stop=1M dec=10"),
    ] {
        let netlist = adapt(&format!("va-analysis-{name}"), &deck(statement));
        assert!(
            matches!(
                netlist.analyses.as_slice(),
                [AnalysisCommand::Hb(_) | AnalysisCommand::Pss(_) | AnalysisCommand::Hbxf(_)]
            ),
            "'{name}' in a Verilog-A deck must lower to its analysis card, got: {:?}",
            netlist.analyses
        );
        assert!(
            !netlist
                .elements
                .iter()
                .any(|element| element.name.eq_ignore_ascii_case(&format!("X{name}1"))),
            "'{name}' in a Verilog-A deck must not become a module instance"
        );
    }
}

#[test]
fn dependent_and_behavioral_sources_lower_to_typed_elements() {
    let netlist = adapt(
        "dependent-sources",
        "simulator lang=spectre\n\
         V1 (in 0) vsource dc=1 type=dc\n\
         R1 (in 0) resistor r=1k\n\
         E1 (o1 0 in 0) vcvs gain=2\n\
         G1 (o2 0 in 0) vccs gm=1m\n\
         B1 (o3 0) bsource v=\"3*V(in)\"\n\
         RA (o1 0) resistor r=1k\n\
         RB (o2 0) resistor r=1k\n\
         RC (o3 0) resistor r=1k\n\
         op1 dc\n",
    );

    let kind = |name: &str| {
        netlist
            .elements
            .iter()
            .find(|element| element.name.eq_ignore_ascii_case(name))
            .unwrap_or_else(|| panic!("{name} is lowered"))
            .kind
            .clone()
    };
    assert!(matches!(kind("EE1"), ElementKind::Vcvs { .. }));
    assert!(matches!(kind("GG1"), ElementKind::Vccs { .. }));
    assert!(matches!(kind("BB1"), ElementKind::BehavioralVoltage { .. }));
    assert!(
        netlist
            .analyses
            .iter()
            .any(|analysis| matches!(analysis, AnalysisCommand::Op))
    );
}

/// `E1 (out 0) vcvs` has only two of its four terminals, and `vcvs` with no
/// gain has no value: both are grammar errors of the master, not of some
/// other card.
#[test]
fn malformed_dependent_and_behavioral_sources_fail_at_their_own_grammar() {
    for (name, source, expected) in [
        (
            "vcvs-arity",
            "simulator lang=spectre\nE1 (out 0) vcvs gain=2\n",
            "requires exactly four nodes",
        ),
        (
            "vcvs-gain",
            "simulator lang=spectre\nE1 (out 0 in 0) vcvs\n",
            "requires gain=",
        ),
        (
            "vccs-extra",
            "simulator lang=spectre\nG1 (out 0 in 0) vccs gm=1m bogus=3\n",
            "unsupported parameters: bogus",
        ),
        (
            "bsource-both",
            "simulator lang=spectre\nB1 (out 0) bsource v=\"1\" i=\"1\"\n",
            "declares both v= and i=",
        ),
        (
            "bsource-neither",
            "simulator lang=spectre\nB1 (out 0) bsource\n",
            "requires v= or i=",
        ),
        (
            "bsource-arity",
            "simulator lang=spectre\nB1 (out 0 extra) bsource v=\"1\"\n",
            "requires exactly two nodes",
        ),
    ] {
        let message = refuse(name, source);
        assert!(
            message.contains(expected),
            "'{name}' returned the wrong diagnostic: {message}"
        );
    }
}

#[test]
fn analyses_lower_to_canonical_cards() {
    let netlist = adapt(
        "analyses",
        "simulator lang=spectre\n\
         V1 (in 0) vsource dc=0 mag=1 type=dc\n\
         R1 (in out) resistor r=1k\n\
         C1 (out 0) capacitor c=1u\n\
         tran1 tran stop=1m step=10u\n\
         ac1 ac start=1 stop=1k dec=5\n\
         dc1 dc dev=V1 start=0 stop=1 step=0.25\n\
         noise1 (out 0) noise start=1 stop=1k dec=5 iprobe=V1\n\
         sweep1 sweep param=gain start=1 stop=3 step=1\n",
    );

    let mut saw_tran = false;
    let mut saw_ac = false;
    let mut saw_dc = false;
    let mut saw_noise = false;
    let mut saw_step = false;
    for analysis in &netlist.analyses {
        match analysis {
            AnalysisCommand::Tran { .. } => saw_tran = true,
            AnalysisCommand::Ac { .. } => saw_ac = true,
            AnalysisCommand::Dc { .. } => saw_dc = true,
            AnalysisCommand::Noise { .. } => saw_noise = true,
            AnalysisCommand::Step(_) => saw_step = true,
            _ => {}
        }
    }
    assert!(saw_tran, "tran lowers to .TRAN");
    assert!(saw_ac, "ac lowers to .AC");
    assert!(saw_dc, "dc dev= lowers to .DC");
    assert!(saw_noise, "noise lowers to .NOISE");
    assert!(saw_step, "sweep param= lowers to .STEP");
}

#[test]
fn malformed_and_ambiguous_analyses_fail_closed() {
    for (name, source, expected) in [
        (
            "tran-no-stop",
            "simulator lang=spectre\ntran1 tran step=1u\n",
            "requires stop=",
        ),
        (
            "tran-solver-control",
            "simulator lang=spectre\ntran1 tran stop=1m errpreset=moderate\n",
            "unsupported parameters: errpreset",
        ),
        (
            "tran-nodes",
            "simulator lang=spectre\ntran1 (a b) tran stop=1m\n",
            "does not take a node list",
        ),
        (
            "dc-unknown-device",
            "simulator lang=spectre\ndc1 dc dev=nosuch start=0 stop=1 step=1\n",
            "not an independent source declared in this source",
        ),
        (
            "dc-param",
            "simulator lang=spectre\ndc1 dc param=gain start=0 stop=1 step=1\n",
            "author .STEP for a parameter sweep",
        ),
        (
            "ac-density",
            "simulator lang=spectre\nac1 ac start=1 stop=1k\n",
            "requires dec= or lin=",
        ),
        (
            "ac-ambiguous-density",
            "simulator lang=spectre\nac1 ac start=1 stop=1k dec=5 lin=10\n",
            "declares both dec= and lin=",
        ),
        (
            "noise-probe-output",
            "simulator lang=spectre\nnoise1 noise start=1 stop=1k dec=5 oprobe=V1 iprobe=V1\n",
            "must name its output node pair",
        ),
        (
            "sweep-dev",
            "simulator lang=spectre\nsweep1 sweep dev=V1 start=0 stop=1 step=1\n",
            "requires param=",
        ),
    ] {
        let message = refuse(name, source);
        assert!(
            message.contains(expected),
            "'{name}' returned the wrong diagnostic: {message}"
        );
    }
}

#[test]
fn save_lowers_named_nets_and_refuses_selectors_it_cannot_express() {
    let netlist = adapt(
        "save-nets",
        "simulator lang=spectre\n\
         V1 (in 0) vsource dc=1 type=dc\n\
         R1 (in out) resistor r=1k\n\
         R2 (out 0) resistor r=1k\n\
         save in out\n\
         op1 dc\n",
    );
    assert!(
        !netlist.saves.is_empty(),
        "a Spectre save statement must reach the canonical save set"
    );

    for (name, source, expected) in [
        (
            "save-terminal",
            "simulator lang=spectre\nR1 (a b) resistor r=1k\nsave R1:1\n",
            "terminal current",
        ),
        (
            "save-option",
            "simulator lang=spectre\nsave depth=2\n",
            "selects an output scope rather than a signal",
        ),
        (
            "save-empty",
            "simulator lang=spectre\nsave\n",
            "names no signals",
        ),
    ] {
        let message = refuse(name, source);
        assert!(
            message.contains(expected),
            "'{name}' returned the wrong diagnostic: {message}"
        );
    }
}

/// A lowered Spectre source and the SPICE card it lowers to must be the same
/// circuit, not merely a similar one.
#[test]
fn lowered_dependent_sources_match_their_spice_equivalents_at_the_operating_point() {
    let spectre = adapt(
        "equivalence-op",
        "simulator lang=spectre\n\
         V1 (in 0) vsource dc=0.75 type=dc\n\
         RS (in 0) resistor r=1k\n\
         E1 (o1 0 in 0) vcvs gain=2\n\
         RA (o1 0) resistor r=1k\n\
         G1 (o2 0 in 0) vccs gm=1m\n\
         RB (o2 0) resistor r=1k\n\
         B1 (o3 0) bsource v=\"3*V(in)\"\n\
         RC (o3 0) resistor r=1k\n\
         op1 dc\n",
    );
    let spice = Netlist::parse(
        "equivalent SPICE deck\n\
         VV1 in 0 0.75\n\
         RRS in 0 1k\n\
         EE1 o1 0 in 0 2\n\
         RRA o1 0 1k\n\
         GG1 o2 0 in 0 1m\n\
         RRB o2 0 1k\n\
         BB1 o3 0 V={3*V(in)}\n\
         RRC o3 0 1k\n\
         .op\n\
         .end\n",
    )
    .expect("equivalent SPICE deck parses");

    let engine = engine();
    let from_spectre = engine.run_dc_op(&spectre).expect("Spectre OP converges");
    let from_spice = engine.run_dc_op(&spice).expect("SPICE OP converges");
    for node in ["in", "o1", "o2", "o3"] {
        let lowered = from_spectre
            .try_voltage_named(node)
            .unwrap_or_else(|| panic!("V({node}) from the Spectre deck"));
        let authored = from_spice
            .try_voltage_named(node)
            .unwrap_or_else(|| panic!("V({node}) from the SPICE deck"));
        assert_eq!(
            lowered.to_bits(),
            authored.to_bits(),
            "V({node}) differs: {lowered} vs {authored}"
        );
    }
}

#[test]
fn lowered_transient_and_ac_analyses_match_their_spice_equivalents() {
    let spectre = adapt(
        "equivalence-tran-ac",
        "simulator lang=spectre\n\
         V1 (in 0) vsource type=sine ampl=1 freq=1K mag=1\n\
         R1 (in mid) resistor r=1k\n\
         C1 (mid 0) capacitor c=1u\n\
         G1 (out 0 mid 0) vccs gm=1m\n\
         RL (out 0) resistor r=1k\n\
         tran1 tran stop=2m step=20u\n",
    );
    let spice = Netlist::parse(
        "equivalent SPICE deck\n\
         VV1 in 0 SIN(0 1 1K 0 0 0) AC 1\n\
         RR1 in mid 1k\n\
         CC1 mid 0 1u\n\
         GG1 out 0 mid 0 1m\n\
         RRL out 0 1k\n\
         .TRAN 20u 2m\n\
         .end\n",
    )
    .expect("equivalent SPICE deck parses");

    let engine = engine();
    let lowered = engine
        .run_tran(&spectre, 2e-3, 20e-6)
        .expect("Spectre transient runs");
    let authored = engine
        .run_tran(&spice, 2e-3, 20e-6)
        .expect("SPICE transient runs");
    assert_eq!(
        lowered.time.len(),
        authored.time.len(),
        "the two decks must produce the same time grid"
    );
    let index = lowered
        .node_names
        .iter()
        .position(|name: &String| name.eq_ignore_ascii_case("out"))
        .expect("out is a solved node");
    let authored_index = authored
        .node_names
        .iter()
        .position(|name: &String| name.eq_ignore_ascii_case("out"))
        .expect("out is a solved node");
    assert_eq!(
        lowered
            .try_voltage_waveform(index)
            .expect("node index in range"),
        authored
            .try_voltage_waveform(authored_index)
            .expect("node index in range"),
        "the lowered vccs must drive the same waveform as the authored G card"
    );

    let ac_point = |netlist: &Netlist| {
        let point = engine
            .run_ac(netlist, &[1.0e3])
            .expect("AC point solves")
            .pop()
            .expect("one requested AC point");
        let index = point
            .node_names
            .iter()
            .position(|name| name.eq_ignore_ascii_case("out"))
            .expect("out is an AC node");
        point.voltages[index]
    };
    let lowered_ac = ac_point(&spectre);
    let authored_ac = ac_point(&spice);
    assert_eq!(
        (lowered_ac.re.to_bits(), lowered_ac.im.to_bits()),
        (authored_ac.re.to_bits(), authored_ac.im.to_bits()),
        "the lowered AC source magnitude must match the authored AC card"
    );
}

#[test]
fn a_module_source_makes_its_masters_instantiable_and_nothing_else_does() {
    let source = DeclaredSource::write("r31_device", "r31_device");
    let declared = adapt(
        "ahdl-include-master",
        &format!(
            "simulator lang=spectre\n\
             ahdl_include \"{}\"\n\
             x1 (a k) my_diode is=1e-14\n",
            source.quoted()
        ),
    );
    let instance = declared
        .elements
        .iter()
        .find(|element| element.name.eq_ignore_ascii_case("Xx1"))
        .unwrap_or_else(|| panic!("the ahdl_include master lowers to a subcircuit instance"));
    assert!(
        matches!(
            &instance.kind,
            ElementKind::Subcircuit { subckt_name, .. }
                if subckt_name.eq_ignore_ascii_case("my_diode")
        ),
        "{:?}",
        instance.kind
    );

    // Without a Verilog-A source in the deck the very same line names nothing,
    // and the adapter must still refuse it rather than mint a dangling master.
    let undeclared = refuse(
        "ahdl-include-absent",
        "simulator lang=spectre\nx1 (a k) my_diode is=1e-14\n",
    );
    assert!(
        undeclared.contains("unknown native Spectre instance master 'my_diode'"),
        "{undeclared}"
    );
}

#[test]
fn a_verilog_a_file_reached_through_include_is_refused_in_favour_of_ahdl_include() {
    let message = refuse(
        "include-verilog-a",
        "simulator lang=spectre\ninclude \"r31_device.va\"\n",
    );
    assert!(message.contains("ahdl_include"), "{message}");
    assert!(message.contains("r31_device.va"), "{message}");
}

#[test]
fn spectre_instance_multiplicity_lowers_to_the_canonical_m_parameter() {
    let source = "simulator lang=spectre\n\
                  subckt cell (p n)\n\
                  R1 (p n) resistor r=1k\n\
                  ends cell\n\
                  x1 (a 0) cell mfactor=2\n";
    let adapted = adapt_spectre_model_library(&PathBuf::from("multiplicity.scs"), source)
        .expect("a Spectre multiplicity lowers");
    assert!(adapted.contains("Xx1 a 0 cell m=2"), "{adapted}");
}

/// A Verilog-A module a Spectre deck pulls in with `ahdl_include` is a master
/// like any other: the deck instantiates it by module name with its own
/// parameters, and the same module reached through the SPICE `.va` route must
/// solve to the same bits.
#[cfg(feature = "veriloga")]
mod ahdl_include_masters {
    use super::{Netlist, adapt, engine, refuse};
    use std::path::PathBuf;

    /// A linear conductance whose value is an instance parameter, so the
    /// operating point proves the parameter reached the module rather than
    /// only that the master resolved.
    const PROBE: &str = "\
module r31_probe(p, n);
    inout p, n;
    electrical p, n;
    parameter real rnom = 1000.0;
    analog I(p, n) <+ V(p, n) / rnom;
endmodule
";

    /// The library file is named after nothing the decks mention, so a master
    /// can only resolve through the module name the source declares — except
    /// under [`Library::write_with_stem`], which exists so the file stem is
    /// itself the name under test.
    struct Library {
        path: PathBuf,
        /// The directory this test created so it could choose the file stem.
        /// Only a directory of our own making is ever removed.
        owned_directory: Option<PathBuf>,
    }

    /// A per-process, per-call suffix, so two runs never share a path.
    fn unique_suffix() -> String {
        let nonce = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .expect("system clock follows the Unix epoch")
            .as_nanos();
        format!("{}_{nonce}", std::process::id())
    }

    impl Library {
        fn write(label: &str) -> Self {
            let path =
                std::env::temp_dir().join(format!("rspice_r31_{label}_{}.va", unique_suffix()));
            std::fs::write(&path, PROBE).expect("write the Verilog-A library");
            Self {
                path,
                owned_directory: None,
            }
        }

        /// The same source under a chosen file stem, in a directory of its own.
        fn write_with_stem(stem: &str) -> Self {
            let directory = std::env::temp_dir().join(format!("rspice_r34_{}", unique_suffix()));
            std::fs::create_dir_all(&directory).expect("create the Verilog-A library directory");
            let path = directory.join(format!("{stem}.va"));
            std::fs::write(&path, PROBE).expect("write the Verilog-A library");
            Self {
                path,
                owned_directory: Some(directory),
            }
        }

        fn quoted(&self) -> String {
            self.path.display().to_string().replace('\\', "/")
        }
    }

    impl Drop for Library {
        fn drop(&mut self) {
            let _ = std::fs::remove_file(&self.path);
            if let Some(directory) = &self.owned_directory {
                let _ = std::fs::remove_dir(directory);
            }
        }
    }

    fn spectre_deck(library: &Library, parameters: &str) -> String {
        format!(
            "simulator lang=spectre\n\
             ahdl_include \"{}\"\n\
             V1 (in 0) vsource dc=1\n\
             R1 (in out) resistor r=1k\n\
             x1 (out 0) r31_probe {parameters}\n\
             op1 dc\n",
            library.quoted()
        )
    }

    fn spice_deck(library: &Library, parameters: &str) -> String {
        format!(
            "equivalent SPICE deck\n\
             .va \"{}\"\n\
             VV1 in 0 1\n\
             RR1 in out 1k\n\
             Xx1 out 0 r31_probe {parameters}\n\
             .op\n\
             .end\n",
            library.quoted()
        )
    }

    #[test]
    fn an_ahdl_included_module_solves_exactly_as_the_spice_route_does() {
        let library = Library::write("parity");
        let spectre = adapt("ahdl-include-parity", &spectre_deck(&library, "rnom=3000"));
        let spice = Netlist::parse(&spice_deck(&library, "rnom=3000"))
            .expect("the SPICE route parses the same module");

        let engine = engine();
        let from_spectre = engine
            .run_dc_op(&spectre)
            .expect("the Spectre deck's operating point converges");
        let from_spice = engine
            .run_dc_op(&spice)
            .expect("the SPICE deck's operating point converges");
        for node in ["in", "out"] {
            let lowered = from_spectre
                .try_voltage_named(node)
                .unwrap_or_else(|| panic!("V({node}) from the Spectre deck"));
            let authored = from_spice
                .try_voltage_named(node)
                .unwrap_or_else(|| panic!("V({node}) from the SPICE deck"));
            assert_eq!(
                lowered.to_bits(),
                authored.to_bits(),
                "V({node}) differs: {lowered} vs {authored}"
            );
        }
        let out = from_spectre
            .try_voltage_named("out")
            .expect("out is a solved node");
        assert!(
            (out - 0.75).abs() < 1e-9,
            "the instance parameter must set the divider ratio, got {out}"
        );
    }

    #[test]
    fn an_ahdl_include_path_that_does_not_exist_is_refused_by_path() {
        // The path is resolved while the deck is read, so the refusal names
        // the file — and every directory searched for it — before a circuit is
        // built, rather than at the first attempt to compile the source.
        let message = refuse(
            "ahdl-include-missing",
            "simulator lang=spectre\n\
             ahdl_include \"r31_absent_library.va\"\n\
             V1 (in 0) vsource dc=1\n\
             R1 (in 0) resistor r=1k\n\
             op1 dc\n",
        );
        assert!(message.contains("r31_absent_library.va"), "{message}");
        assert!(
            message.contains("r31_absent_library.va not found (looked in the deck's folder"),
            "{message}"
        );
    }

    #[test]
    fn a_parameter_the_module_does_not_declare_is_refused_by_name_on_both_routes() {
        let library = Library::write("unknown-parameter");
        let spectre = adapt(
            "ahdl-include-unknown-parameter",
            &spectre_deck(&library, "nosuch=1"),
        );
        let spice = Netlist::parse(&spice_deck(&library, "nosuch=1"))
            .expect("the SPICE route parses the same instance");
        let engine = engine();
        for (route, netlist) in [("Spectre", &spectre), ("SPICE", &spice)] {
            let message = engine
                .run_dc_op(netlist)
                .err()
                .unwrap_or_else(|| {
                    panic!("{route} accepted a parameter the module does not declare")
                })
                .to_string();
            assert!(
                message.to_ascii_lowercase().contains("nosuch"),
                "{route}: {message}"
            );
        }
    }

    /// Both dialects resolve a master against the deck's own subcircuits
    /// before the modules a Verilog-A source declares, so a `subckt` shadows
    /// an `ahdl_include`d module of the same name on either route.
    #[test]
    fn a_deck_subcircuit_shadows_an_ahdl_included_module_of_the_same_name() {
        let library = Library::write("shadow");
        let spectre = adapt(
            "ahdl-include-shadow",
            &format!(
                "simulator lang=spectre\n\
                 ahdl_include \"{}\"\n\
                 subckt r31_probe (p n)\n\
                 RS (p n) resistor r=3k\n\
                 ends r31_probe\n\
                 V1 (in 0) vsource dc=1\n\
                 R1 (in out) resistor r=1k\n\
                 x1 (out 0) r31_probe\n\
                 op1 dc\n",
                library.quoted()
            ),
        );
        let spice = Netlist::parse(&format!(
            "equivalent SPICE deck\n\
             .va \"{}\"\n\
             .subckt r31_probe p n\n\
             RRS p n 3k\n\
             .ends r31_probe\n\
             VV1 in 0 1\n\
             RR1 in out 1k\n\
             Xx1 out 0 r31_probe\n\
             .op\n\
             .end\n",
            library.quoted()
        ))
        .expect("the SPICE route parses the shadowing deck");

        let engine = engine();
        let from_spectre = engine
            .run_dc_op(&spectre)
            .expect("the shadowing Spectre deck solves");
        let from_spice = engine
            .run_dc_op(&spice)
            .expect("the shadowing SPICE deck solves");
        let lowered = from_spectre
            .try_voltage_named("out")
            .expect("out is a solved node");
        let authored = from_spice
            .try_voltage_named("out")
            .expect("out is a solved node");
        assert_eq!(
            lowered.to_bits(),
            authored.to_bits(),
            "{lowered} {authored}"
        );
        assert!(
            (lowered - 0.75).abs() < 1e-9,
            "the deck's own subcircuit must supply the 3k leg, got {lowered}"
        );
    }

    /// The shadowing above is silent no longer, and the Spectre route says it
    /// through the adapter: `ahdl_include` lowers to `.VERILOGA` and `subckt`
    /// to `.subckt`, so both dialects reach the same check and word it the
    /// same way on the same lines.
    #[test]
    fn a_shadowed_ahdl_included_master_warns_identically_on_both_dialects() {
        let library = Library::write_with_stem("r31_probe");
        let spectre = adapt(
            "ahdl-include-shadow-warning",
            &format!(
                "simulator lang=spectre\n\
                 ahdl_include \"{}\"\n\
                 subckt r31_probe (p n)\n\
                 RS (p n) resistor r=3k\n\
                 ends r31_probe\n\
                 V1 (in 0) vsource dc=1\n\
                 R1 (in out) resistor r=1k\n\
                 x1 (out 0) r31_probe\n\
                 op1 dc\n",
                library.quoted()
            ),
        );
        let spice = Netlist::parse(&format!(
            "equivalent SPICE deck\n\
             .va \"{}\"\n\
             .subckt r31_probe p n\n\
             RRS p n 3k\n\
             .ends r31_probe\n\
             VV1 in 0 1\n\
             RR1 in out 1k\n\
             Xx1 out 0 r31_probe\n\
             .op\n\
             .end\n",
            library.quoted()
        ))
        .expect("the SPICE route parses the shadowing deck");

        for (route, netlist) in [("spectre", &spectre), ("spice", &spice)] {
            assert_eq!(netlist.diagnostics.len(), 1, "{route}");
            assert_eq!(
                netlist.diagnostics[0].code, "shadowed-instance-master",
                "{route}"
            );
            assert_eq!(netlist.diagnostics[0].line, 3, "{route}");
        }
        assert_eq!(spectre.diagnostics[0].message, spice.diagnostics[0].message);
        let message = &spectre.diagnostics[0].message;
        assert!(
            message.starts_with("Instance master R31_PROBE is defined in more than one namespace:"),
            "{message}"
        );
        assert!(message.contains(".subckt r31_probe at line 3"), "{message}");
        assert!(
            message.contains("the .VERILOGA file stem of '") && message.contains("at line 2"),
            "{message}"
        );
        assert!(
            message.ends_with("; the deck's .subckt is used"),
            "{message}"
        );
    }
}
