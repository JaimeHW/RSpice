use super::*;
use crate::engine::{QpacAnalysisResult, QpacResultMetadata};
use crate::execution::schema::SignalOwner;

/// A pumped multiplier: the probe at `rf` mixes with both tones, so its
/// response lands on the sidebands beside the input tuple and not on it.
const DECK: &str = "QPAC sidebands\n\
                    V1 l1 0 SIN(0 1 1k)\n\
                    V2 l2 0 SIN(0 1 1.4142135623730951k)\n\
                    Vrf rf 0 DC 0\n\
                    B1 0 out I=1m*V(rf)*(1+V(l1))*(1+V(l2))\n\
                    R1 out 0 1k\n\
                    .QPSS 1k 1.4142135623730951k HARMS=1\n\
                    .QPAC LIST=(10,37) SOURCE=Vrf INLATTICE=(0,0) OUT=V(out) OUTLATTICE=(1,-1) MAG=.5 PHASE=30\n\
                    .QPAC LIST=(10,37) SOURCE=Vrf INLATTICE=(0,0) MAG=.5 PHASE=30\n\
                    .QPAC LIST=(10,37) SOURCE=Vrf INLATTICE=(0,0) MINLATTICE=(0,-3) MAXLATTICE=(3,0) MAG=.5 PHASE=30\n\
                    .end\n";

/// Each `.QPAC` card of [`DECK`], run and published.
fn documents() -> Vec<(QpacAnalysisResult, AnalysisResultDocument)> {
    let netlist = Netlist::parse(DECK).unwrap();
    let engine = Engine::new(SimulationConfig::default());
    let limits = crate::ResourceLimits::default();
    let mut cards = netlist.analyses.iter();
    let Some(crate::netlist::AnalysisCommand::Qpss(qpss)) = cards.next() else {
        panic!("the deck opens with its QPSS")
    };
    let point = engine
        .run_qpss(
            &netlist,
            crate::engine::QpssConfig::from_qpss_card(qpss).unwrap(),
        )
        .unwrap();
    cards
        .map(|card| {
            let crate::netlist::AnalysisCommand::Qpac(card) = card else {
                panic!("the deck runs only QPAC after its QPSS")
            };
            let result = engine
                .run_qpac_card_from_qpss_with_abort(&netlist, card, &point, &NoAbort)
                .unwrap();
            let document = AnalysisResultDocument::from_qpac(
                instance(AnalysisKind::Qpac),
                instance(AnalysisKind::Qpss),
                &result,
                &limits,
                &NoAbort,
            )
            .unwrap()
            .build()
            .unwrap();
            (result, document)
        })
        .collect()
}

fn complex_samples(signal: &ResultSignal) -> Vec<(u64, u64)> {
    let SeriesValues::Complex { samples } = signal.values() else {
        panic!("{} is complex", signal.descriptor().display_name())
    };
    samples
        .iter()
        .map(|sample| {
            let sample = sample.expect("every sample is present");
            (sample.real.to_bits(), sample.imaginary.to_bits())
        })
        .collect()
}

fn signal<'a>(document: &'a AnalysisResultDocument, name: &str) -> &'a ResultSignal {
    document
        .signals()
        .iter()
        .find(|signal| signal.descriptor().display_name() == name)
        .unwrap_or_else(|| {
            panic!(
                "{name} is published: {:?}",
                document
                    .signals()
                    .iter()
                    .map(|signal| signal.descriptor().display_name())
                    .collect::<Vec<_>>()
            )
        })
}

/// A QPAC that names no output publishes, at the tuple a named run reads,
/// exactly the node and branch series the named run publishes, and a
/// sideband the pump fills is not zero.
#[test]
fn a_qpac_without_an_output_publishes_the_named_runs_series_at_every_sideband() {
    let runs = documents();
    let [
        (named_result, named),
        (unnamed_result, unnamed),
        (_, bounded),
    ] = runs.as_slice()
    else {
        panic!("three QPAC cards")
    };
    let mut compared = 0;
    for series in named.signals() {
        if matches!(series.descriptor().owner(), SignalOwner::Analysis) {
            continue;
        }
        let name = QpacResultMetadata::sideband_name(series.descriptor().display_name(), &[1, -1]);
        let sideband = signal(unnamed, &name);
        assert_eq!(sideband.descriptor().owner(), series.descriptor().owner());
        assert_eq!(sideband.descriptor().unit(), series.descriptor().unit());
        assert_eq!(complex_samples(sideband), complex_samples(series), "{name}");
        compared += 1;
    }
    assert_eq!(
        compared,
        named_result.metadata.node_names.len() + named_result.metadata.branch_names.len(),
        "every node and branch is compared"
    );
    let response = complex_samples(signal(unnamed, "V(OUT)[sb=(1,-1)]"));
    assert!(
        response
            .iter()
            .all(|&(re, im)| f64::from_bits(re).hypot(f64::from_bits(im)) > 1e-6),
        "the pump moves the probe into (1,-1)"
    );
    // Each tuple is placed in frequency: the named run's output tuple sits
    // where the named run puts its output.
    assert_eq!(
        signal(unnamed, "output_frequency[sb=(1,-1)]").values(),
        signal(named, "output_frequency").values()
    );

    // Every retained tuple is reported, and the bounds keep only those inside
    // them that the lattice holds.
    let tuples = |document: &AnalysisResultDocument| {
        document
            .signals()
            .iter()
            .filter_map(|signal| {
                signal
                    .descriptor()
                    .display_name()
                    .strip_prefix("V(OUT)[sb=")
                    .map(str::to_owned)
            })
            .collect::<Vec<_>>()
    };
    assert_eq!(tuples(unnamed).len(), unnamed_result.metadata.tuples.len());
    assert_eq!(
        tuples(bounded),
        ["(0,-1)]", "(0,0)]", "(1,-1)]", "(1,0)]"],
        "MINLATTICE=(0,-3) MAXLATTICE=(3,0) within one harmonic of each tone"
    );

    // The document reads back, and a sample that differs from the retained
    // solve does not.
    let json = unnamed.to_json().unwrap();
    assert_eq!(&AnalysisResultDocument::from_json(&json).unwrap(), unnamed);
    let mut changed = serde_json::from_str::<serde_json::Value>(&json).unwrap();
    let index = unnamed
        .signals()
        .iter()
        .position(|signal| signal.descriptor().display_name() == "V(OUT)[sb=(1,-1)]")
        .unwrap();
    changed["signals"][index]["values"]["samples"][0]["real"] = serde_json::json!(1.0);
    assert!(AnalysisResultDocument::from_json(&changed.to_string()).is_err());
    // A request that writes an output node without its tuple is no request.
    let mut changed = serde_json::from_str::<serde_json::Value>(&json).unwrap();
    changed["payload"]["result"]["metadata"]["request"]["output_node"] = serde_json::json!("out");
    assert!(AnalysisResultDocument::from_json(&changed.to_string()).is_err());
}
